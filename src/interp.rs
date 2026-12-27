//! Program execution: variables, expressions, and statements.

use crate::files::{io_error, File};
use crate::lexer::{quoted, Tok, BAD};
use crate::num::Num;
use crate::parser::*;
use crate::screen::{Output, Screen, COLS, CYAN, LIGHT_GREEN, ROWS};
use crate::term::{self, Term};
use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::rc::Rc;
use std::time::{Duration, Instant, SystemTime};

/// Why execution left the normal path.
#[derive(Debug)]
pub enum Stop {
    Err(String),
    Break,
    End,
    Quit,
}

impl From<&str> for Stop {
    fn from(s: &str) -> Stop {
        Stop::Err(s.into())
    }
}

pub type R<T> = Result<T, Stop>;

fn err<T>(s: &str) -> R<T> {
    Err(s.into())
}

#[derive(Clone, Debug)]
pub enum Value {
    Num(Num),
    Str(Bytes),
}

impl Value {
    fn num(self) -> R<Num> {
        match self {
            Value::Num(n) => Ok(n),
            Value::Str(_) => err("STRING-NUMBER MISMATCH"),
        }
    }
    fn str(self) -> R<Bytes> {
        match self {
            Value::Str(s) => Ok(s),
            Value::Num(_) => err("STRING-NUMBER MISMATCH"),
        }
    }
    fn default(is_str: bool) -> Value {
        if is_str { Value::Str(Rc::from(&b""[..])) } else { Value::Num(Num::ZERO) }
    }
}

struct Array {
    dims: Vec<usize>,
    /// Grows to the highest element written; the rest read as unset.
    data: Vec<Value>,
}

enum Var {
    Unset,
    Scalar(Value),
    Array(Array),
    Def(bool, Code),
}

struct Loop {
    var: usize,
    limit: Num,
    step: Num,
    body: usize,
}

enum Flow {
    Next,
    Jump(usize),
}

/// Strings carry a one-byte length on the console, which programs can observe.
const MAX_STRING: usize = 255;

/// The console's random seed at power-up and at every RUN.
const SEED: u16 = 0x3567;

pub struct Interp {
    pub term: Option<Term>,
    pub screen: Screen,
    pub program: BTreeMap<u16, Vec<Tok>>,
    names: Names,
    vars: Vec<Var>,
    lines: Vec<(u16, Rc<Stmt>)>,
    pc: usize,
    /// Line being executed, for error messages; None in immediate mode.
    cur: Option<u16>,
    loops: Vec<Loop>,
    subs: Vec<usize>,
    data: Vec<(u16, Bytes)>,
    data_pos: usize,
    base: usize,
    seed: u16,
    files: BTreeMap<i64, File>,
    breaks: BTreeSet<u16>,
    trace: bool,
    /// Where CONTINUE resumes.
    cont: Option<usize>,
    key_unit: i64,
    sound_until: Instant,
    /// Statements per second, if throttled.
    pub speed: Option<f64>,
    next_at: Instant,
    ticks: u64,
    /// Keyboard lines for running without a terminal (tests).
    pub script: VecDeque<Vec<u8>>,
    /// The screen as it was when the last program stopped, before the console
    /// took its own characters and colors back.
    pub last_frame: Option<Frame>,
    /// Without a terminal, stop a program the first time it looks for a key and
    /// finds none: that is where it waits to be looked at (`--screenshot`).
    pub stop_at_key: bool,
    /// The last program stopped because INPUT had nothing left to read.
    pub input_ran_out: bool,
    /// The message the last program stopped with, if it stopped on an error.
    pub last_error: Option<String>,
}

/// What a picture of the screen needs.
#[derive(Clone)]
pub struct Frame {
    pub cells: [[u8; COLS]; ROWS],
    pub patterns: [[u8; 8]; 256],
    pub colors: [(u8, u8); 32],
    pub backdrop: u8,
}

impl Interp {
    pub fn new(term: Option<Term>) -> Interp {
        let now = Instant::now();
        Interp {
            term,
            screen: Screen::new(),
            program: BTreeMap::new(),
            names: Names::default(),
            vars: Vec::new(),
            lines: Vec::new(),
            pc: 0,
            cur: None,
            loops: Vec::new(),
            subs: Vec::new(),
            data: Vec::new(),
            data_pos: 0,
            base: 0,
            seed: SEED,
            files: BTreeMap::new(),
            breaks: BTreeSet::new(),
            trace: false,
            cont: None,
            key_unit: 5,
            sound_until: now,
            speed: None,
            next_at: now,
            ticks: 0,
            script: VecDeque::new(),
            last_frame: None,
            stop_at_key: false,
            input_ran_out: false,
            last_error: None,
        }
    }

    // ---- running ----

    /// Forget variables and any suspended program; edits and NEW do this.
    pub fn reset(&mut self) {
        self.names = Names::default();
        self.vars.clear();
        self.lines.clear();
        self.loops.clear();
        self.subs.clear();
        self.data.clear();
        self.data_pos = 0;
        self.base = 0;
        self.cont = None;
        self.close_all();
    }

    fn close_all(&mut self) {
        for (_, mut f) in std::mem::take(&mut self.files) {
            if f.finish().is_err() {
                self.screen.println("* I/O ERROR 16");
            }
        }
    }

    pub fn forget_breaks(&mut self) {
        self.breaks.clear();
        self.trace = false;
    }

    /// The RUN command.
    pub fn run(&mut self, from: Option<u16>) -> R<()> {
        if self.program.is_empty() {
            return err("CAN'T DO THAT");
        }
        self.reset();
        self.seed = SEED;
        self.key_unit = 5;
        for (&n, toks) in &self.program {
            self.lines.push((n, Rc::new(parse(toks, &mut self.names))));
        }
        self.pc = match from {
            Some(n) => self.find(n)?,
            None => 0,
        };
        let r = self.prescan();
        self.execute(r)
    }

    /// The CONTINUE command.
    pub fn resume(&mut self) -> R<()> {
        match self.cont.take() {
            Some(pc) => {
                self.pc = pc;
                self.execute(Ok(()))
            }
            None => err("CAN'T CONTINUE"),
        }
    }

    fn execute(&mut self, ready: R<()>) -> R<()> {
        self.screen.backdrop = LIGHT_GREEN;
        self.screen.dirty = true;
        if let Some(t) = &mut self.term {
            t.forget_keys();
        }
        self.next_at = Instant::now();
        self.input_ran_out = false;
        let result: R<()> = ready.and_then(|_| loop {
            if let Err(e) = self.step() {
                break Err(e);
            }
        });
        let at = self.cur.take();
        self.last_frame = Some(Frame {
            cells: self.screen.cells,
            patterns: self.screen.patterns,
            colors: self.screen.colors,
            backdrop: self.screen.backdrop,
        });
        self.last_error = None;
        if self.screen.col > 0 {
            self.screen.newline();
        }
        self.screen.reset(CYAN);
        match result {
            Err(Stop::Break) => {
                self.cont = Some(self.pc);
                self.screen.newline();
                self.screen.println(&format!("* BREAKPOINT AT {}", at.unwrap_or(0)));
                self.screen.newline();
                return Ok(());
            }
            Err(Stop::Err(m)) => {
                let said = match at {
                    Some(n) => format!("* {m} IN {n}"),
                    None => format!("* {m}"),
                };
                self.screen.newline();
                self.screen.println(&said);
                self.last_error = Some(said);
                self.screen.newline();
            }
            Err(Stop::Quit) => {
                self.close_all();
                return Err(Stop::Quit);
            }
            _ => {
                self.screen.newline();
                self.screen.println("** DONE **");
                self.screen.newline();
            }
        }
        self.close_all();
        Ok(())
    }

    /// Declarations take effect before the program starts, as on the console.
    fn prescan(&mut self) -> R<()> {
        let mut depth = 0i64;
        for i in 0..self.lines.len() {
            let (n, s) = self.lines[i].clone();
            self.cur = Some(n);
            match &*s {
                Stmt::Dim(v) => self.dim(v)?,
                Stmt::OptionBase(b) => self.base = *b,
                Stmt::Def { id, param, body } => {
                    self.grow(*id)?;
                    if !matches!(self.vars[*id], Var::Unset) {
                        return err("NAME CONFLICT");
                    }
                    self.vars[*id] = Var::Def(*param, body.clone());
                }
                Stmt::Data(raw) => {
                    let items = split_items(raw).ok_or(Stop::from("DATA ERROR"))?;
                    self.data.extend(items.into_iter().map(|d| (n, d)));
                }
                Stmt::For { .. } => depth += 1,
                Stmt::Next(_) => depth -= 1,
                _ => {}
            }
        }
        self.cur = None;
        if depth != 0 { err("FOR-NEXT ERROR") } else { Ok(()) }
    }

    fn step(&mut self) -> R<()> {
        let Some((n, stmt)) = self.lines.get(self.pc).cloned() else { return Err(Stop::End) };
        self.cur = Some(n);
        self.pace()?;
        // A breakpoint is spent when reached, so CONTINUE can get past it.
        if self.breaks.remove(&n) {
            return Err(Stop::Break);
        }
        if self.trace {
            self.screen.item(format!("<{n}>").as_bytes());
        }
        match self.exec(&stmt)? {
            Flow::Next => self.pc += 1,
            Flow::Jump(t) => self.pc = t,
        }
        Ok(())
    }

    /// Called per statement: throttle, and look at the outside world sometimes.
    fn pace(&mut self) -> R<()> {
        self.ticks = self.ticks.wrapping_add(1);
        if let Some(rate) = self.speed {
            let now = Instant::now();
            if now < self.next_at {
                self.sleep_until(self.next_at)?;
            } else if now - self.next_at > Duration::from_millis(100) {
                self.next_at = now;
            }
            self.next_at += Duration::from_secs_f64(1.0 / rate);
        }
        if self.ticks % 64 == 0 { self.service(Duration::ZERO) } else { Ok(()) }
    }

    fn service(&mut self, wait: Duration) -> R<()> {
        if let Some(t) = &mut self.term {
            t.render_if_due(&mut self.screen);
            t.pump(wait, false);
            if t.quit {
                return Err(Stop::Quit);
            }
            if std::mem::take(&mut t.brk) {
                return Err(Stop::Break);
            }
        }
        Ok(())
    }

    fn sleep_until(&mut self, until: Instant) -> R<()> {
        while self.term.is_some() {
            let left = until.saturating_duration_since(Instant::now());
            if left.is_zero() {
                break;
            }
            if left < Duration::from_millis(1) {
                std::thread::sleep(left);
            } else {
                self.service(left.min(Duration::from_millis(16)))?;
            }
        }
        Ok(())
    }

    fn find(&self, n: u16) -> R<usize> {
        self.lines.binary_search_by_key(&n, |l| l.0).map_err(|_| "BAD LINE NUMBER".into())
    }

    /// A statement typed without a line number.
    pub fn immediate(&mut self, toks: &[Tok]) -> R<()> {
        self.cur = None;
        let stmt = parse(toks, &mut self.names);
        match &stmt {
            Stmt::Data(_) | Stmt::Def { .. } | Stmt::For { .. } | Stmt::Next(_) | Stmt::Goto(_)
            | Stmt::Gosub(_) | Stmt::Return | Stmt::On { .. } | Stmt::If(..) | Stmt::Input { .. }
            | Stmt::OptionBase(_) => err("CAN'T DO THAT"),
            Stmt::Break(v) if v.is_empty() => err("CAN'T DO THAT"),
            Stmt::Dim(v) => self.dim(v),
            s => self.exec(s).map(|_| ()),
        }
    }

    fn warning(&mut self, what: &str) {
        if self.screen.col > 0 {
            self.screen.newline();
        }
        self.screen.println("* WARNING:");
        let at = self.cur.map(|n| format!(" IN {n}")).unwrap_or_default();
        self.screen.println(&format!("  {what}{at}"));
    }

    // ---- variables ----

    fn grow(&mut self, id: usize) -> R<()> {
        if id >= self.vars.len() {
            self.vars.try_reserve(id + 1 - self.vars.len()).map_err(|_| Stop::from("MEMORY FULL"))?;
            self.vars.resize_with(id + 1, || Var::Unset);
        }
        Ok(())
    }

    fn dim(&mut self, v: &[(usize, Vec<usize>)]) -> R<()> {
        for (id, dims) in v {
            self.grow(*id)?;
            if !matches!(self.vars[*id], Var::Unset) {
                return err("NAME CONFLICT");
            }
            if dims.iter().any(|d| *d < self.base) {
                return err("BAD VALUE");
            }
            self.vars[*id] = Var::Array(Array { dims: dims.clone(), data: Vec::new() });
        }
        Ok(())
    }

    /// Flat position of an element; first use of an array dimensions it to 10.
    fn element(&mut self, id: usize, subs: &[i64]) -> R<usize> {
        self.grow(id)?;
        if matches!(self.vars[id], Var::Unset) {
            self.vars[id] = Var::Array(Array { dims: vec![10; subs.len()], data: Vec::new() });
        }
        let Var::Array(a) = &self.vars[id] else { return err("NAME CONFLICT") };
        if a.dims.len() != subs.len() {
            return err("NAME CONFLICT");
        }
        let mut at = 0usize;
        for (&s, &d) in subs.iter().zip(&a.dims) {
            if s < self.base as i64 || s as u64 > d as u64 {
                return err("BAD SUBSCRIPT");
            }
            at = d
                .checked_add(1 - self.base)
                .and_then(|n| at.checked_mul(n))
                .and_then(|n| n.checked_add(s as usize - self.base))
                .ok_or(Stop::from("MEMORY FULL"))?;
        }
        Ok(at)
    }

    fn assign(&mut self, v: &LRef, val: Value) -> R<()> {
        let is_str = self.names.is_str[v.id];
        if is_str != matches!(val, Value::Str(_)) {
            return err("STRING-NUMBER MISMATCH");
        }
        if v.subs.is_empty() {
            self.grow(v.id)?;
            return match &mut self.vars[v.id] {
                Var::Scalar(x) => {
                    *x = val;
                    Ok(())
                }
                x @ Var::Unset => {
                    *x = Var::Scalar(val);
                    Ok(())
                }
                _ => err("NAME CONFLICT"),
            };
        }
        let mut subs = Vec::new();
        for s in &v.subs {
            subs.push(self.integer(s)?);
        }
        let at = self.element(v.id, &subs)?;
        if let Var::Array(a) = &mut self.vars[v.id] {
            if at >= a.data.len() {
                a.data.try_reserve(at + 1 - a.data.len()).map_err(|_| Stop::from("MEMORY FULL"))?;
                a.data.resize(at + 1, Value::default(is_str));
            }
            a.data[at] = val;
        }
        Ok(())
    }

    fn set(&mut self, a: &Arg, n: i64) -> R<()> {
        let t = a.target.as_ref().ok_or(Stop::from(BAD))?;
        self.assign(t, Value::Num(Num::from_i64(n)))
    }

    // ---- expressions ----

    fn eval(&mut self, code: &Code) -> R<Value> {
        // Calls of DEF functions nest on this heap stack, not the host's.
        let mut frames: Vec<(Code, usize, Option<Value>, usize)> = vec![(code.clone(), 0, None, usize::MAX)];
        let mut st: Vec<Value> = Vec::new();
        let mut big = false;
        fn pop(st: &mut Vec<Value>) -> R<Value> {
            st.pop().ok_or(Stop::from(BAD))
        }
        while let Some(top) = frames.last_mut() {
            let Some(op) = top.0.get(top.1).cloned() else {
                let done = frames.pop();
                if let (Some(f), Some(v)) = (done, st.last()) {
                    if f.3 != usize::MAX && self.names.is_str[f.3] != matches!(v, Value::Str(_)) {
                        return err("STRING-NUMBER MISMATCH");
                    }
                }
                continue;
            };
            top.1 += 1;
            match op {
                Op::Num(n) => st.push(Value::Num(n)),
                Op::Str(s) => st.push(Value::Str(s)),
                Op::Param => st.push(top.2.clone().ok_or(Stop::from(BAD))?),
                Op::Var(id) => {
                    self.grow(id)?;
                    match &self.vars[id] {
                        Var::Scalar(v) => st.push(v.clone()),
                        Var::Unset => st.push(Value::default(self.names.is_str[id])),
                        Var::Def(false, body) => {
                            if frames.iter().any(|f| f.3 == id) {
                                return err("MEMORY FULL"); // endless recursion
                            }
                            frames.push((body.clone(), 0, None, id));
                        }
                        _ => return err("NAME CONFLICT"),
                    }
                }
                Op::Index(id, n) => {
                    self.grow(id)?;
                    if let Var::Def(has_param, body) = &self.vars[id] {
                        if !has_param || n != 1 {
                            return err("NAME CONFLICT");
                        }
                        if frames.iter().any(|f| f.3 == id) {
                            return err("MEMORY FULL");
                        }
                        let arg = pop(&mut st)?;
                        frames.push((body.clone(), 0, Some(arg), id));
                        continue;
                    }
                    let mut subs = [0i64; 3]; // three dimensions is the language's maximum
                    for s in subs[..n].iter_mut().rev() {
                        *s = small(pop(&mut st)?.num()?)?;
                    }
                    let at = self.element(id, &subs[..n])?;
                    let v = match &self.vars[id] {
                        Var::Array(a) => a.data.get(at).cloned(),
                        _ => None,
                    };
                    st.push(v.unwrap_or_else(|| Value::default(self.names.is_str[id])));
                }
                Op::Neg => {
                    let n = pop(&mut st)?.num()?;
                    st.push(Value::Num(n.neg()));
                }
                Op::Bin(b) => {
                    let y = pop(&mut st)?;
                    let x = pop(&mut st)?;
                    let v = self.binary(b, x, y, &mut big)?;
                    st.push(v);
                }
                Op::Func(f, n) => {
                    let args = st.split_off(st.len() - n);
                    let v = self.function(f, args, &mut big)?;
                    st.push(v);
                }
            }
        }
        if big {
            self.warning("NUMBER TOO BIG");
        }
        pop(&mut st)
    }

    fn binary(&mut self, op: Bin, x: Value, y: Value, big: &mut bool) -> R<Value> {
        if op == Bin::Cat {
            let mut s = x.str()?.to_vec();
            s.extend_from_slice(&y.str()?);
            if s.len() > MAX_STRING {
                s.truncate(MAX_STRING);
                self.warning("STRING TRUNCATED");
            }
            return Ok(Value::Str(s.into()));
        }
        if matches!(op, Bin::Eq | Bin::Ne | Bin::Lt | Bin::Le | Bin::Gt | Bin::Ge) {
            let o = match (x, y) {
                (Value::Num(a), Value::Num(b)) => a.cmp(b),
                (Value::Str(a), Value::Str(b)) => a.cmp(&b),
                _ => return err("STRING-NUMBER MISMATCH"),
            };
            let t = match op {
                Bin::Eq => o == Ordering::Equal,
                Bin::Ne => o != Ordering::Equal,
                Bin::Lt => o == Ordering::Less,
                Bin::Le => o != Ordering::Greater,
                Bin::Gt => o == Ordering::Greater,
                _ => o != Ordering::Less,
            };
            return Ok(Value::Num(if t { Num::ONE.neg() } else { Num::ZERO }));
        }
        let (a, b) = (x.num()?, y.num()?);
        Ok(Value::Num(match op {
            Bin::Add => a.add(b, big),
            Bin::Sub => a.sub(b, big),
            Bin::Mul => a.mul(b, big),
            Bin::Div => a.div(b, big),
            _ => a.pow(b, big).ok_or(Stop::from("BAD VALUE"))?,
        }))
    }

    fn function(&mut self, f: &str, args: Vec<Value>, big: &mut bool) -> R<Value> {
        let bad = || Stop::from("BAD ARGUMENT");
        let mut args = args.into_iter();
        let mut arg = || args.next().ok_or(Stop::from(BAD));
        let int = |n: usize| Value::Num(Num::from_i64(n as i64));
        Ok(match f {
            "RND" => Value::Num(self.rnd()),
            "ASC" => Value::Num(Num::from_i64(*arg()?.str()?.first().ok_or_else(bad)? as i64)),
            "LEN" => int(arg()?.str()?.len()),
            "VAL" => {
                let s = arg()?.str()?;
                Value::Num(Num::parse(s.trim_ascii(), big).ok_or_else(bad)?)
            }
            "POS" => {
                let (s, t, n) = (arg()?.str()?, arg()?.str()?, small(arg()?.num()?)?);
                if n < 1 {
                    return err("BAD VALUE");
                }
                let from = n as usize - 1;
                if from >= s.len() {
                    return Ok(int(0));
                }
                if t.is_empty() {
                    return Ok(int(n as usize));
                }
                int(s[from..].windows(t.len()).position(|w| *w == *t).map_or(0, |p| p + from + 1))
            }
            "SEG$" => {
                let (s, p, n) = (arg()?.str()?, small(arg()?.num()?)?, small(arg()?.num()?)?);
                if p < 1 || n < 0 {
                    return err("BAD VALUE");
                }
                let from = (p as usize - 1).min(s.len());
                Value::Str(s[from..(from + n as usize).min(s.len())].into())
            }
            _ => {
                let x = arg()?.num()?;
                match f {
                    "CHR$" => {
                        let n = small(x)?;
                        if n < 0 {
                            return err("BAD VALUE");
                        }
                        return Ok(Value::Str(Rc::from([n as u8])));
                    }
                    "STR$" => return Ok(Value::Str(x.text().into_bytes().into())),
                    "EOF" => {
                        let f = self.files.get_mut(&small(x)?).ok_or(Stop::from("FILE ERROR"))?;
                        return Ok(int(f.eof()? as usize));
                    }
                    _ => {}
                }
                let v = x.to_f64();
                Value::Num(match f {
                    "ABS" => x.abs(),
                    "INT" => x.int(),
                    "SGN" if x.is_zero() => Num::ZERO,
                    "SGN" => if x.is_neg() { Num::ONE.neg() } else { Num::ONE },
                    "SQR" if v < 0.0 => return Err(bad()),
                    "LOG" if v <= 0.0 => return Err(bad()),
                    "SIN" | "COS" | "TAN" if v.abs() >= 1.5707963266375e10 => return Err(bad()),
                    "SQR" => Num::from_f64(v.sqrt(), big),
                    "LOG" => Num::from_f64(v.ln(), big),
                    "EXP" => Num::from_f64(v.exp(), big),
                    "SIN" => Num::from_f64(v.sin(), big),
                    "COS" => Num::from_f64(v.cos(), big),
                    "TAN" => Num::from_f64(v.tan(), big),
                    "ATN" => Num::from_f64(v.atan(), big),
                    _ => return err(BAD),
                })
            }
        })
    }

    /// The console's RND: a 16-bit congruential generator makes each radix-100
    /// digit in turn, so an unseeded program always starts .5291877823...
    fn rnd(&mut self) -> Num {
        let mut digit = || {
            self.seed = self.seed.wrapping_mul(0x6FE5).wrapping_add(0x7AB9);
            (self.seed.swap_bytes() % 100) as u8
        };
        let (mut exp, mut d) = (-1, [0; 7]);
        d[0] = digit();
        while d[0] == 0 {
            exp -= 1;
            d[0] = digit();
        }
        for x in &mut d[1..] {
            *x = digit();
        }
        Num::from_digits(exp, d)
    }

    fn number(&mut self, c: &Code) -> R<Num> {
        self.eval(c)?.num()
    }
    fn string(&mut self, c: &Code) -> R<Bytes> {
        self.eval(c)?.str()
    }
    fn integer(&mut self, c: &Code) -> R<i64> {
        small(self.number(c)?)
    }
    fn ranged(&mut self, c: &Code, lo: i64, hi: i64) -> R<i64> {
        match self.integer(c)? {
            n if n >= lo && n <= hi => Ok(n),
            _ => err("BAD VALUE"),
        }
    }

    // ---- statements ----

    fn exec(&mut self, s: &Stmt) -> R<Flow> {
        match s {
            Stmt::Nop | Stmt::Data(_) | Stmt::Def { .. } | Stmt::Dim(_) | Stmt::OptionBase(_) => {}
            Stmt::Bad(m) => return err(m),
            Stmt::Let(v, e) => {
                let val = self.eval(e)?;
                self.assign(v, val)?;
            }
            Stmt::Print(file, items) => self.print(file, items)?,
            Stmt::Input { file, prompt, vars } => match file {
                Some(f) => self.input_file(f, vars)?,
                None => self.input(prompt, vars)?,
            },
            Stmt::Read(vars) => {
                for v in vars {
                    let d = self.data.get(self.data_pos).ok_or(Stop::from("DATA ERROR"))?.1.clone();
                    self.data_pos += 1;
                    let val = self.convert(v, d).ok_or(Stop::from("DATA ERROR"))?;
                    self.assign(v, val)?;
                }
            }
            Stmt::Restore(n) => {
                let n = n.unwrap_or(0);
                self.data_pos = self.data.partition_point(|d| d.0 < n);
            }
            Stmt::RestoreFile(f) => self.file(f)?.rewind()?,
            Stmt::If(c, yes, no) => {
                if !self.number(c)?.is_zero() {
                    return Ok(Flow::Jump(self.find(*yes)?));
                } else if let Some(n) = no {
                    return Ok(Flow::Jump(self.find(*n)?));
                }
            }
            Stmt::For { var, from, to, step } => {
                let start = self.number(from)?;
                let limit = self.number(to)?;
                let step = match step {
                    Some(s) => self.number(s)?,
                    None => Num::ONE,
                };
                if step.is_zero() {
                    return err("BAD VALUE");
                }
                self.assign(&LRef { id: *var, subs: vec![] }, Value::Num(start))?;
                self.loops.retain(|l| l.var != *var);
                if past(start, limit, step) {
                    return Ok(Flow::Jump(self.after_next(self.pc)?));
                }
                self.loops.push(Loop { var: *var, limit, step, body: self.pc + 1 });
            }
            Stmt::Next(var) => {
                let i = self.loops.iter().rposition(|l| l.var == *var).ok_or(Stop::from("CAN'T DO THAT"))?;
                self.loops.truncate(i + 1);
                let (limit, step, body) = (self.loops[i].limit, self.loops[i].step, self.loops[i].body);
                let v = self.eval(&Rc::from([Op::Var(*var)]))?.num()?.add(step, &mut false);
                self.assign(&LRef { id: *var, subs: vec![] }, Value::Num(v))?;
                if !past(v, limit, step) {
                    return Ok(Flow::Jump(body));
                }
                self.loops.pop();
            }
            Stmt::Goto(n) => return Ok(Flow::Jump(self.find(*n)?)),
            Stmt::Gosub(n) => return self.gosub(*n),
            Stmt::Return => {
                return self.subs.pop().map(Flow::Jump).ok_or("CAN'T DO THAT".into());
            }
            Stmt::On { sel, gosub, targets } => {
                let i = self.ranged(sel, 1, targets.len() as i64)?;
                let n = targets[i as usize - 1];
                return if *gosub { self.gosub(n) } else { Ok(Flow::Jump(self.find(n)?)) };
            }
            Stmt::Randomize(seed) => {
                self.seed = match seed {
                    Some(e) => self.number(e)?.first_word(),
                    None => SystemTime::now()
                        .duration_since(SystemTime::UNIX_EPOCH)
                        .map_or(SEED, |d| (d.as_nanos() / 1000) as u16),
                }
            }
            Stmt::Stop => return Err(Stop::End),
            Stmt::Call(name, args) => self.call(name, args)?,
            Stmt::Open { file, name, mode, width, supported } => {
                let n = self.ranged(file, 1, 255)?;
                let name = self.string(name)?;
                let width = match width {
                    Some(w) => self.ranged(w, 1, 255)? as usize,
                    None => 80,
                };
                if self.files.contains_key(&n) {
                    return err("FILE ERROR");
                }
                if !supported {
                    return err("I/O ERROR 02");
                }
                self.files.insert(n, File::open(&name, *mode, width)?);
            }
            Stmt::Close(f, delete) => {
                let n = self.ranged(f, 1, 255)?;
                let mut f = self.files.remove(&n).ok_or(Stop::from("FILE ERROR"))?;
                f.finish()?;
                if *delete {
                    std::fs::remove_file(&f.path).map_err(|_| io_error(1, 7))?;
                }
            }
            Stmt::Delete(e) => {
                let name = self.string(e)?;
                std::fs::remove_file(crate::files::path(&name)).map_err(|_| io_error(7, 7))?;
            }
            Stmt::Break(v) if v.is_empty() => {
                self.pc += 1; // CONTINUE resumes after this line
                return Err(Stop::Break);
            }
            Stmt::Break(v) => self.breaks.extend(v),
            Stmt::Unbreak(v) if v.is_empty() => self.breaks.clear(),
            Stmt::Unbreak(v) => self.breaks.retain(|n| !v.contains(n)),
            Stmt::Trace(on) => self.trace = *on,
        }
        Ok(Flow::Next)
    }

    fn gosub(&mut self, n: u16) -> R<Flow> {
        let to = self.find(n)?;
        self.subs.try_reserve(1).map_err(|_| Stop::from("MEMORY FULL"))?;
        self.subs.push(self.pc + 1);
        Ok(Flow::Jump(to))
    }

    fn after_next(&self, from: usize) -> R<usize> {
        let mut depth = 0;
        for (i, (_, s)) in self.lines.iter().enumerate().skip(from) {
            match **s {
                Stmt::For { .. } => depth += 1,
                Stmt::Next(_) => {
                    depth -= 1;
                    if depth == 0 {
                        return Ok(i + 1);
                    }
                }
                _ => {}
            }
        }
        err("FOR-NEXT ERROR")
    }

    fn file(&mut self, c: &Code) -> R<&mut File> {
        let n = self.ranged(c, 1, 255)?;
        self.files.get_mut(&n).ok_or("FILE ERROR".into())
    }

    fn print(&mut self, file: &Option<Code>, items: &[Item]) -> R<()> {
        let mut number = 0;
        if let Some(f) = file {
            number = self.ranged(f, 0, 255)?; // #0 is the screen
            if number != 0 {
                self.files.get(&number).ok_or(Stop::from("FILE ERROR"))?;
            }
        }
        for item in items {
            let val = match item {
                Item::Expr(e) => Some(self.eval(e)?),
                Item::Tab(e) => Some(Value::Num(Num::from_i64(self.integer(e)?))),
                Item::Sep(_) => None,
            };
            let out: &mut dyn Output = match self.files.get_mut(&number) {
                Some(f) => f,
                None => &mut self.screen,
            };
            match (item, val) {
                (Item::Sep(b','), _) => out.zone(),
                (Item::Sep(b':'), _) => out.newline(),
                (Item::Tab(_), Some(Value::Num(n))) => out.tab(small(n)?),
                (_, Some(Value::Str(s))) => out.item(&s),
                (_, Some(Value::Num(n))) => {
                    let t = n.text();
                    out.item(if n.is_neg() { t } else { format!(" {t}") }.as_bytes());
                    if out.col() < out.width() {
                        out.put(b' ');
                    }
                }
                _ => {}
            }
        }
        if !matches!(items.last(), Some(Item::Sep(_))) {
            match self.files.get_mut(&number) {
                Some(f) => f.newline(),
                None => self.screen.newline(),
            }
        }
        match self.files.get_mut(&number) {
            Some(f) => f.check(),
            None => Ok(()),
        }
    }

    fn convert(&self, v: &LRef, s: Bytes) -> Option<Value> {
        if self.names.is_str[v.id] {
            return Some(Value::Str(s));
        }
        Num::parse(&s, &mut false).map(Value::Num)
    }

    fn input(&mut self, prompt: &Option<Code>, vars: &[LRef]) -> R<()> {
        match prompt {
            Some(p) => {
                let p = self.string(p)?;
                self.screen.print(&p);
            }
            None => self.screen.print(b"? "),
        }
        loop {
            let line = self.readline(Vec::new(), None)?.0;
            let vals = split_items(&line).filter(|i| i.len() == vars.len()).and_then(|items| {
                vars.iter().zip(items).map(|(v, s)| self.convert(v, s)).collect::<Option<Vec<_>>>()
            });
            if let Some(vals) = vals {
                for (v, val) in vars.iter().zip(vals) {
                    self.assign(v, val)?;
                }
                return Ok(());
            }
            self.warning("INPUT ERROR");
            self.screen.print(b"TRY AGAIN: ");
        }
    }

    fn input_file(&mut self, f: &Code, vars: &[LRef]) -> R<()> {
        let mut items = VecDeque::new();
        for v in vars {
            if items.is_empty() {
                let rec = self.file(f)?.read()?;
                items = split_items(&rec).ok_or_else(|| io_error(2, 7))?.into();
            }
            let val = items.pop_front().and_then(|s| self.convert(v, s)).ok_or_else(|| io_error(2, 7))?;
            self.assign(v, val)?;
        }
        Ok(())
    }

    // ---- CALL subprograms ----

    fn call(&mut self, name: &str, args: &[Arg]) -> R<()> {
        let count = |lo: usize, hi: usize| {
            if (lo..=hi).contains(&args.len()) { Ok(()) } else { err(BAD) }
        };
        match name {
            "CLEAR" => {
                count(0, 0)?;
                self.screen.clear();
            }
            "SCREEN" => {
                count(1, 1)?;
                self.screen.backdrop = self.ranged(&args[0].code, 1, 16)? as u8;
                self.screen.dirty = true;
            }
            "COLOR" => {
                count(3, 3)?;
                let set = self.ranged(&args[0].code, 1, 16)? as usize;
                let fg = self.ranged(&args[1].code, 1, 16)? as u8;
                let bg = self.ranged(&args[2].code, 1, 16)? as u8;
                self.screen.colors[set + 3] = (fg, bg); // set 1 starts at code 32
                self.screen.dirty = true;
            }
            "CHAR" => {
                count(2, 2)?;
                let code = self.ranged(&args[0].code, 32, 159)? as usize;
                let hex = self.string(&args[1].code)?;
                let mut pat = [0u8; 8]; // the VDP's 8x8 cell
                for (i, &c) in hex.iter().take(16).enumerate() {
                    let d = match c {
                        b'0'..=b'9' => c - b'0',
                        b'A'..=b'F' => c - b'A' + 10,
                        _ => return err("BAD VALUE"),
                    };
                    pat[i / 2] |= if i % 2 == 0 { d << 4 } else { d };
                }
                self.screen.patterns[code] = pat;
                self.screen.dirty = true;
            }
            "HCHAR" | "VCHAR" => {
                count(3, 4)?;
                let mut r = self.ranged(&args[0].code, 1, ROWS as i64)? as usize - 1;
                let mut c = self.ranged(&args[1].code, 1, COLS as i64)? as usize - 1;
                let ch = self.ranged(&args[2].code, 0, 32767)? as u8;
                let n = match args.get(3) {
                    Some(a) => self.ranged(&a.code, 0, 32767)?,
                    None => 1,
                };
                for _ in 0..n {
                    self.screen.cells[r][c] = ch;
                    if name == "HCHAR" {
                        c += 1;
                        if c == COLS {
                            c = 0;
                            r = (r + 1) % ROWS;
                        }
                    } else {
                        r += 1;
                        if r == ROWS {
                            r = 0;
                            c = (c + 1) % COLS;
                        }
                    }
                }
                self.screen.dirty = true;
            }
            "GCHAR" => {
                count(3, 3)?;
                let r = self.ranged(&args[0].code, 1, ROWS as i64)? as usize - 1;
                let c = self.ranged(&args[1].code, 1, COLS as i64)? as usize - 1;
                self.set(&args[2], self.screen.cells[r][c] as i64)?;
            }
            "KEY" => {
                count(3, 3)?;
                let unit = self.ranged(&args[0].code, 0, 5)?;
                if unit >= 3 {
                    self.key_unit = unit;
                }
                let unit = if unit == 0 { self.key_unit } else { unit };
                self.service(Duration::ZERO)?;
                let mut key = self.term.as_mut().and_then(Term::key);
                if key.is_none() && self.term.is_none() && self.stop_at_key {
                    return Err(Stop::Quit);
                }
                if key.is_none() {
                    // Polling loops are how BASIC waits; do not spin the host.
                    self.service(Duration::from_millis(1))?;
                    key = self.term.as_mut().and_then(Term::key);
                }
                let (k, s) = match key.and_then(|(k, new)| Some((key_code(unit, k)?, new))) {
                    Some((k, new)) => (k, if new { 1 } else { -1 }),
                    None => (-1, 0),
                };
                self.set(&args[1], k)?;
                self.set(&args[2], s)?;
            }
            "JOYST" => {
                count(3, 3)?;
                let unit = self.ranged(&args[0].code, 1, 2)?;
                self.service(Duration::ZERO)?;
                let on = |k: u16| match &self.term {
                    Some(t) if unit == 1 && t.holding(k) => 4,
                    _ => 0,
                };
                let (x, y) = (on(9) - on(8), on(11) - on(10));
                self.set(&args[1], x)?;
                self.set(&args[2], y)?;
            }
            "SOUND" => {
                // Silent, but it keeps time: a new sound waits for the last one
                // unless its duration is negative.
                count(3, 9)?;
                let ms = self.integer(&args[0].code)?;
                if ms == 0 || ms.abs() > 4250 {
                    return err("BAD VALUE");
                }
                for a in &args[1..] {
                    self.number(&a.code)?;
                }
                if ms > 0 {
                    self.sleep_until(self.sound_until)?;
                }
                self.sound_until = Instant::now() + Duration::from_millis(ms.unsigned_abs());
            }
            _ => return err("BAD NAME"),
        }
        Ok(())
    }

    // ---- line editor ----

    /// Edit a line starting at the print position. With `history`, this is the
    /// command line: up and down recall commands, or return to step through
    /// program lines. Returns the text and the key that ended it.
    pub fn readline(&mut self, init: Vec<u8>, history: Option<&[Vec<u8>]>) -> R<(Vec<u8>, u16)> {
        use crate::screen::{LEFT, WIDTH};
        if self.term.is_none() {
            let Some(line) = self.script.pop_front() else {
                // A running program wanted a line; at the prompt this is just the end.
                self.input_ran_out |= self.cur.is_some();
                return Err(Stop::Quit);
            };
            self.screen.print(&init);
            self.screen.print(&line);
            self.screen.newline();
            return Ok(([init, line].concat(), 13));
        }
        let start = self.screen.col;
        let mut buf = init;
        let mut cur = buf.len();
        let mut overtype = false;
        let mut recall = history.map_or(0, |h| h.len());
        // Row of the first character; negative once it has scrolled away.
        let mut anchor = ROWS as isize - 1;
        let mut drawn = 0;
        let place = |i: usize| (((start + i) / WIDTH) as isize, LEFT + (start + i) % WIDTH);
        let mut blink = Instant::now();
        let end = loop {
            // Lay out: keep the cursor visible, and the tail too if possible.
            let (row, col) = place(cur);
            if anchor + row < 0 {
                anchor = -row;
            } else {
                let over = anchor + place(cur.max(buf.len())).0 - (ROWS as isize - 1);
                for _ in 0..over.min(anchor + row) {
                    self.screen.scroll();
                    anchor -= 1;
                }
            }
            for i in 0..buf.len().max(drawn) {
                let (r, c) = place(i);
                if let Some(line) = usize::try_from(anchor + r).ok().and_then(|r| self.screen.cells.get_mut(r)) {
                    line[c] = *buf.get(i).unwrap_or(&b' ');
                }
            }
            drawn = buf.len();
            self.screen.dirty = true;
            let at = ((anchor + row) as usize, col);
            let key = loop {
                let on = blink.elapsed().as_millis() / 270 % 2 == 0;
                let cursor = on.then_some(at);
                if self.screen.cursor != cursor {
                    self.screen.cursor = cursor;
                    self.screen.dirty = true;
                }
                let Some(t) = &mut self.term else { return Err(Stop::Quit) };
                if t.queue.is_empty() {
                    t.render_if_due(&mut self.screen);
                    t.pump(Duration::from_millis(if self.screen.dirty { 5 } else { 30 }), true);
                }
                if t.quit {
                    return Err(Stop::Quit);
                }
                if std::mem::take(&mut t.brk) {
                    t.queue.clear();
                    self.screen.cursor = None;
                    self.screen.newline();
                    if history.is_some() {
                        return Ok((buf, 2)); // command mode decides
                    }
                    return Err(Stop::Break);
                }
                if let Some(k) = t.queue.pop_front() {
                    break k;
                }
            };
            blink = Instant::now();
            match key {
                13 => break 13,
                8 => cur = cur.saturating_sub(1),
                9 => cur = (cur + 1).min(buf.len()),
                10 | 11 if history.is_some() => {
                    let h = history.unwrap_or(&[]);
                    if buf.first().is_some_and(|c| c.is_ascii_digit()) {
                        break key;
                    }
                    recall = if key == 11 { recall.saturating_sub(1) } else { (recall + 1).min(h.len()) };
                    buf = h.get(recall).cloned().unwrap_or_default();
                    cur = buf.len();
                }
                3 if cur < buf.len() => {
                    buf.remove(cur);
                }
                4 => overtype = !overtype,
                7 | 149 => {
                    buf.clear();
                    cur = 0;
                }
                term::BACKSPACE if cur > 0 => {
                    cur -= 1;
                    buf.remove(cur);
                }
                term::HOME | 129 => cur = 0,
                term::END | 133 => cur = buf.len(),
                32..=126 => {
                    if overtype && cur < buf.len() {
                        buf[cur] = key as u8;
                    } else {
                        buf.insert(cur, key as u8);
                    }
                    cur += 1;
                }
                _ => {}
            }
        };
        self.screen.cursor = None;
        // Leave the print position on the line after the text.
        let last = anchor + place(buf.len().saturating_sub(1)).0;
        for _ in 0..(last + 2 - ROWS as isize).max(0) {
            self.screen.scroll();
        }
        self.screen.col = 0;
        Ok((buf, end))
    }
}

fn past(v: Num, limit: Num, step: Num) -> bool {
    v.cmp(limit) == if step.is_neg() { Ordering::Less } else { Ordering::Greater }
}

/// Integers in BASIC statements are 16-bit on the console.
fn small(n: Num) -> R<i64> {
    match n.round() {
        Some(v @ -32768..=32767) => Ok(v),
        _ => err("BAD VALUE"),
    }
}

/// Split DATA or INPUT text at commas; None if a quoted item is malformed.
fn split_items(s: &[u8]) -> Option<Vec<Bytes>> {
    let mut out = Vec::new();
    let mut i = 0;
    loop {
        while s.get(i) == Some(&b' ') {
            i += 1;
        }
        if s.get(i) == Some(&b'"') {
            let (text, next) = quoted(s, i)?;
            i = next;
            while s.get(i) == Some(&b' ') {
                i += 1;
            }
            if i < s.len() && s[i] != b',' {
                return None;
            }
            out.push(text.into());
        } else {
            let n = s[i..].iter().position(|&c| c == b',').unwrap_or(s.len() - i);
            out.push(s[i..i + n].trim_ascii().into());
            i += n;
        }
        if i >= s.len() {
            return Some(out);
        }
        i += 1;
    }
}

/// What CALL KEY reports for a key in the given keyboard mode.
fn key_code(unit: i64, k: u16) -> Option<i64> {
    let k = if k == term::BACKSPACE { 8 } else { k };
    if unit == 1 || unit == 2 {
        // The split keyboard: position in the string is the code.
        let half: &[u8] = if unit == 1 { b"XASDWER2345TFVCZBGQ1" } else { b"MHJKUIO7890PL.,N/;Y6" };
        let c = match k {
            term::TAB if unit == 1 => b'Q', // the joystick's fire button
            11 if unit == 1 => b'E',
            10 if unit == 1 => b'X',
            9 if unit == 1 => b'D',
            8 if unit == 1 => b'S',
            32..=126 => (k as u8).to_ascii_uppercase(),
            _ => return None,
        };
        return half.iter().position(|&h| h == c).map(|p| p as i64);
    }
    match k {
        256.. => None,
        97..=122 if unit == 3 => Some(k as i64 - 32),
        _ => Some(k as i64),
    }
}

//! Turns token lines into statements. Expressions compile to postfix code with
//! an explicit operator stack, so nesting depth is bounded only by memory.

use crate::lexer::{Tok, BAD, FUNCTIONS};
use crate::num::Num;
use std::collections::HashMap;
use std::rc::Rc;

pub type Bytes = Rc<[u8]>;
pub type Code = Rc<[Op]>;
type R<T> = Result<T, &'static str>;

#[derive(Clone, Debug)]
pub enum Op {
    Num(Num),
    Str(Bytes),
    Var(usize),
    /// Array element or user function call, with the argument count.
    Index(usize, usize),
    /// The argument of the DEF being evaluated.
    Param,
    Func(&'static str, usize),
    Neg,
    Bin(Bin),
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Bin {
    Add, Sub, Mul, Div, Pow, Cat, Eq, Ne, Lt, Le, Gt, Ge,
}

#[derive(Clone, Debug)]
pub struct LRef {
    pub id: usize,
    pub subs: Vec<Code>,
}

#[derive(Clone, Debug)]
pub enum Item {
    Expr(Code),
    Tab(Code),
    Sep(u8),
}

#[derive(Clone, Debug)]
pub struct Arg {
    pub code: Code,
    pub target: Option<LRef>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Mode {
    Input, Output, Append, Update,
}

#[derive(Clone, Debug)]
pub enum Stmt {
    Nop,
    Bad(&'static str),
    Data(Vec<u8>),
    Def { id: usize, param: bool, body: Code },
    Dim(Vec<(usize, Vec<usize>)>),
    OptionBase(usize),
    Let(LRef, Code),
    Print(Option<Code>, Vec<Item>),
    Input { file: Option<Code>, prompt: Option<Code>, vars: Vec<LRef> },
    Read(Vec<LRef>),
    Restore(Option<u16>),
    RestoreFile(Code),
    If(Code, u16, Option<u16>),
    For { var: usize, from: Code, to: Code, step: Option<Code> },
    Next(usize),
    Goto(u16),
    Gosub(u16),
    Return,
    On { sel: Code, gosub: bool, targets: Vec<u16> },
    Randomize(Option<Code>),
    Stop,
    Call(String, Vec<Arg>),
    Open { file: Code, name: Code, mode: Mode, width: Option<Code>, supported: bool },
    Close(Code, bool),
    Delete(Code),
    Break(Vec<u16>),
    Unbreak(Vec<u16>),
    Trace(bool),
}

/// Variable names, numbered in order of first appearance.
#[derive(Default)]
pub struct Names {
    ids: HashMap<String, usize>,
    pub is_str: Vec<bool>,
}

impl Names {
    pub fn id(&mut self, name: &str) -> usize {
        if let Some(&i) = self.ids.get(name) {
            return i;
        }
        let i = self.is_str.len();
        self.ids.insert(name.into(), i);
        self.is_str.push(name.ends_with('$'));
        i
    }
}

pub fn line_number(s: &str) -> R<u16> {
    // 32767 is the largest line number the language defines.
    if !s.bytes().all(|c| c.is_ascii_digit()) {
        return Err(BAD);
    }
    match s.parse::<u16>() {
        Ok(n @ 1..=32767) => Ok(n),
        _ => Err("BAD LINE NUMBER"),
    }
}

pub fn parse(toks: &[Tok], names: &mut Names) -> Stmt {
    let mut p = Parser { t: toks, i: 0, names, param: None };
    match p.statement() {
        Ok(s) if p.i == toks.len() => s,
        Ok(_) => Stmt::Bad(BAD),
        Err(e) => Stmt::Bad(e),
    }
}

struct Parser<'a> {
    t: &'a [Tok],
    i: usize,
    names: &'a mut Names,
    param: Option<usize>,
}

/// Entries on the operator stack while compiling an expression.
enum Pending {
    Op(u8, Op),
    Paren,
    Func(&'static str, usize),
    Index(usize, usize),
}

impl Parser<'_> {
    fn peek(&self) -> Option<&Tok> {
        self.t.get(self.i)
    }
    fn op(&mut self, c: u8) -> bool {
        let hit = self.peek() == Some(&Tok::Op(c));
        self.i += hit as usize;
        hit
    }
    fn kw(&mut self, k: &str) -> bool {
        let hit = matches!(self.peek(), Some(Tok::Kw(x)) if *x == k);
        self.i += hit as usize;
        hit
    }
    fn need(&mut self, c: u8) -> R<()> {
        if self.op(c) { Ok(()) } else { Err(BAD) }
    }
    fn need_kw(&mut self, k: &str) -> R<()> {
        if self.kw(k) { Ok(()) } else { Err(BAD) }
    }
    fn end(&self) -> bool {
        self.i >= self.t.len()
    }
    fn name(&mut self) -> R<String> {
        match self.peek() {
            Some(Tok::Name(n)) => {
                let n = n.clone();
                self.i += 1;
                Ok(n)
            }
            _ => Err(BAD),
        }
    }
    fn line(&mut self) -> R<u16> {
        match self.peek() {
            Some(Tok::Num(n)) => {
                let n = line_number(n)?;
                self.i += 1;
                Ok(n)
            }
            _ => Err(BAD),
        }
    }
    fn lines(&mut self) -> R<Vec<u16>> {
        let mut v = vec![self.line()?];
        while self.op(b',') {
            v.push(self.line()?);
        }
        Ok(v)
    }
    fn integer(&mut self) -> R<usize> {
        match self.peek() {
            Some(Tok::Num(n)) => {
                let n = n.parse().map_err(|_| BAD)?;
                self.i += 1;
                Ok(n)
            }
            _ => Err(BAD),
        }
    }

    fn lref(&mut self) -> R<LRef> {
        let name = self.name()?;
        let id = self.names.id(&name);
        let mut subs = Vec::new();
        if self.op(b'(') {
            subs.push(self.expr()?);
            while self.op(b',') {
                subs.push(self.expr()?);
            }
            self.need(b')')?;
            if subs.len() > 3 {
                return Err(BAD); // the language allows at most three dimensions
            }
        }
        Ok(LRef { id, subs })
    }
    fn lrefs(&mut self) -> R<Vec<LRef>> {
        let mut v = vec![self.lref()?];
        while self.op(b',') {
            v.push(self.lref()?);
        }
        Ok(v)
    }

    fn expr(&mut self) -> R<Code> {
        let mut out: Vec<Op> = Vec::new();
        let mut st: Vec<Pending> = Vec::new();
        fn unwind(out: &mut Vec<Op>, st: &mut Vec<Pending>, prec: u8) {
            while matches!(st.last(), Some(Pending::Op(p, _)) if *p >= prec) {
                if let Some(Pending::Op(_, o)) = st.pop() {
                    out.push(o);
                }
            }
        }
        loop {
            // An operand, preceded by any signs and opening parentheses.
            let tok = self.peek().ok_or(BAD)?.clone();
            self.i += 1;
            match tok {
                Tok::Op(b'-') => {
                    st.push(Pending::Op(6, Op::Neg));
                    continue;
                }
                Tok::Op(b'+') => continue,
                Tok::Op(b'(') => {
                    st.push(Pending::Paren);
                    continue;
                }
                Tok::Num(s) => {
                    let n = Num::parse(s.as_bytes(), &mut false).ok_or(BAD)?;
                    out.push(Op::Num(n));
                }
                Tok::Str(s) => out.push(Op::Str(s.into())),
                Tok::Name(n) => {
                    let id = self.names.id(&n);
                    if self.op(b'(') {
                        st.push(Pending::Index(id, 1));
                        continue;
                    }
                    out.push(if self.param == Some(id) { Op::Param } else { Op::Var(id) });
                }
                Tok::Kw("RND") => out.push(Op::Func("RND", 0)),
                Tok::Kw(k) if k != "TAB" && FUNCTIONS.contains(&k) => {
                    self.need(b'(')?;
                    st.push(Pending::Func(k, 1));
                    continue;
                }
                _ => return Err(BAD),
            }
            // Closing parentheses, then a binary operator, comma, or the end.
            loop {
                let c = match self.peek() {
                    Some(Tok::Op(c)) => *c,
                    _ => 0,
                };
                let next = match (c, self.t.get(self.i + 1)) {
                    (_, Some(Tok::Op(n))) => *n,
                    _ => 0,
                };
                let (prec, bin, len) = match (c, next) {
                    (b'^', _) => (7, Bin::Pow, 1),
                    (b'*', _) => (5, Bin::Mul, 1),
                    (b'/', _) => (5, Bin::Div, 1),
                    (b'+', _) => (4, Bin::Add, 1),
                    (b'-', _) => (4, Bin::Sub, 1),
                    (b'&', _) => (3, Bin::Cat, 1),
                    (b'<', b'>') => (2, Bin::Ne, 2),
                    (b'<', b'=') => (2, Bin::Le, 2),
                    (b'>', b'=') => (2, Bin::Ge, 2),
                    (b'<', _) => (2, Bin::Lt, 1),
                    (b'>', _) => (2, Bin::Gt, 1),
                    (b'=', _) => (2, Bin::Eq, 1),
                    _ => {
                        unwind(&mut out, &mut st, 0);
                        match (c, st.last_mut()) {
                            (_, None) => return Ok(out.into()),
                            (b')', Some(_)) => {
                                self.i += 1;
                                match st.pop() {
                                    Some(Pending::Func(f, n)) => {
                                        let want = match f {
                                            "SEG$" | "POS" => 3,
                                            _ => 1,
                                        };
                                        if n != want {
                                            return Err(BAD);
                                        }
                                        out.push(Op::Func(f, n));
                                    }
                                    Some(Pending::Index(id, n)) => {
                                        if n > 3 {
                                            return Err(BAD);
                                        }
                                        out.push(Op::Index(id, n));
                                    }
                                    _ => {}
                                }
                                continue;
                            }
                            (b',', Some(Pending::Func(_, n) | Pending::Index(_, n))) => {
                                *n += 1;
                                self.i += 1;
                                break;
                            }
                            _ => return Err(BAD),
                        }
                    }
                };
                self.i += len;
                unwind(&mut out, &mut st, prec);
                st.push(Pending::Op(prec, Op::Bin(bin)));
                break;
            }
        }
    }

    fn file(&mut self) -> R<Option<Code>> {
        if self.op(b'#') { Ok(Some(self.expr()?)) } else { Ok(None) }
    }

    fn statement(&mut self) -> R<Stmt> {
        let kw = match self.peek() {
            None => return Ok(Stmt::Nop),
            Some(Tok::Name(_)) => "LET",
            Some(Tok::Kw(k)) => {
                let k = *k;
                self.i += 1;
                k
            }
            _ => return Err(BAD),
        };
        Ok(match kw {
            "LET" => {
                let v = self.lref()?;
                self.need(b'=')?;
                Stmt::Let(v, self.expr()?)
            }
            "REM" => {
                self.i = self.t.len();
                Stmt::Nop
            }
            "DATA" => match self.peek() {
                Some(Tok::Raw(r)) => {
                    let r = r.clone();
                    self.i += 1;
                    Stmt::Data(r)
                }
                _ => return Err(BAD),
            },
            "PRINT" | "DISPLAY" => {
                let file = self.file()?;
                if file.is_some() && !self.end() {
                    self.need(b':')?;
                }
                let mut items = Vec::new();
                let mut value = false;
                while let Some(t) = self.peek() {
                    if let Tok::Op(c @ (b',' | b';' | b':')) = *t {
                        self.i += 1;
                        items.push(Item::Sep(c));
                        value = false;
                        continue;
                    }
                    if value {
                        return Err(BAD);
                    }
                    items.push(if self.kw("TAB") {
                        self.need(b'(')?;
                        let e = self.expr()?;
                        self.need(b')')?;
                        Item::Tab(e)
                    } else {
                        Item::Expr(self.expr()?)
                    });
                    value = true;
                }
                Stmt::Print(file, items)
            }
            "INPUT" => {
                let file = self.file()?;
                let mut prompt = None;
                if file.is_some() {
                    self.need(b':')?;
                } else {
                    let start = self.i;
                    match self.expr() {
                        Ok(e) if self.op(b':') => prompt = Some(e),
                        _ => self.i = start,
                    }
                }
                Stmt::Input { file, prompt, vars: self.lrefs()? }
            }
            "READ" => Stmt::Read(self.lrefs()?),
            "RESTORE" => {
                if let Some(f) = self.file()? {
                    Stmt::RestoreFile(f)
                } else if self.end() {
                    Stmt::Restore(None)
                } else {
                    Stmt::Restore(Some(self.line()?))
                }
            }
            "IF" => {
                let c = self.expr()?;
                self.need_kw("THEN")?;
                let yes = self.line()?;
                let no = if self.kw("ELSE") { Some(self.line()?) } else { None };
                Stmt::If(c, yes, no)
            }
            "FOR" => {
                let name = self.name()?;
                let var = self.names.id(&name);
                if name.ends_with('$') {
                    return Err(BAD);
                }
                self.need(b'=')?;
                let from = self.expr()?;
                self.need_kw("TO")?;
                let to = self.expr()?;
                let step = if self.kw("STEP") { Some(self.expr()?) } else { None };
                Stmt::For { var, from, to, step }
            }
            "NEXT" => {
                let n = self.name()?;
                Stmt::Next(self.names.id(&n))
            }
            "GOTO" => Stmt::Goto(self.line()?),
            "GOSUB" => Stmt::Gosub(self.line()?),
            "GO" => {
                if self.kw("TO") {
                    Stmt::Goto(self.line()?)
                } else {
                    self.need_kw("SUB")?;
                    Stmt::Gosub(self.line()?)
                }
            }
            "RETURN" => Stmt::Return,
            "ON" => {
                let sel = self.expr()?;
                let go = self.kw("GO");
                let gosub = if go { self.kw("SUB") } else { self.kw("GOSUB") };
                if !gosub {
                    self.need_kw(if go { "TO" } else { "GOTO" })?;
                }
                Stmt::On { sel, gosub, targets: self.lines()? }
            }
            "RANDOMIZE" => Stmt::Randomize(if self.end() { None } else { Some(self.expr()?) }),
            "STOP" | "END" => Stmt::Stop,
            "DIM" => {
                let mut v = Vec::new();
                loop {
                    let n = self.name()?;
                    self.need(b'(')?;
                    let mut d = vec![self.integer()?];
                    while self.op(b',') {
                        d.push(self.integer()?);
                    }
                    self.need(b')')?;
                    if d.len() > 3 {
                        return Err(BAD);
                    }
                    v.push((self.names.id(&n), d));
                    if !self.op(b',') {
                        break Stmt::Dim(v);
                    }
                }
            }
            "OPTION" => {
                self.need_kw("BASE")?;
                match self.integer()? {
                    b @ 0..=1 => Stmt::OptionBase(b),
                    _ => return Err(BAD),
                }
            }
            "DEF" => {
                let n = self.name()?;
                let id = self.names.id(&n);
                if self.op(b'(') {
                    let p = self.name()?;
                    self.param = Some(self.names.id(&p));
                    self.need(b')')?;
                }
                self.need(b'=')?;
                let body = self.expr()?;
                Stmt::Def { id, param: self.param.is_some(), body }
            }
            "CALL" => {
                let n = self.name()?;
                let mut args = Vec::new();
                if self.op(b'(') {
                    loop {
                        let start = self.i;
                        let code = self.expr()?;
                        let after = self.i;
                        self.i = start;
                        let target = self.lref().ok().filter(|_| self.i == after);
                        self.i = after;
                        args.push(Arg { code, target });
                        if !self.op(b',') {
                            break;
                        }
                    }
                    self.need(b')')?;
                }
                Stmt::Call(n, args)
            }
            "OPEN" => {
                let file = self.file()?.ok_or(BAD)?;
                self.need(b':')?;
                let name = self.expr()?;
                let (mut mode, mut width, mut supported) = (Mode::Update, None, true);
                while self.op(b',') {
                    let Some(Tok::Kw(k)) = self.peek() else { return Err(BAD) };
                    let k = *k;
                    self.i += 1;
                    match k {
                        "INPUT" => mode = Mode::Input,
                        "OUTPUT" => mode = Mode::Output,
                        "APPEND" => mode = Mode::Append,
                        "UPDATE" => mode = Mode::Update,
                        "DISPLAY" | "PERMANENT" => {}
                        "INTERNAL" => supported = false,
                        "SEQUENTIAL" | "RELATIVE" => {
                            supported &= k == "SEQUENTIAL";
                            if !self.end() && self.peek() != Some(&Tok::Op(b',')) {
                                self.expr()?; // initial size: meaningless here
                            }
                        }
                        "VARIABLE" | "FIXED" => {
                            if !self.end() && self.peek() != Some(&Tok::Op(b',')) {
                                width = Some(self.expr()?);
                            }
                        }
                        _ => return Err(BAD),
                    }
                }
                Stmt::Open { file, name, mode, width, supported }
            }
            "CLOSE" => {
                let file = self.file()?.ok_or(BAD)?;
                let delete = self.op(b':');
                if delete {
                    self.need_kw("DELETE")?;
                }
                Stmt::Close(file, delete)
            }
            "DELETE" => Stmt::Delete(self.expr()?),
            "BREAK" => Stmt::Break(if self.end() { vec![] } else { self.lines()? }),
            "UNBREAK" => Stmt::Unbreak(if self.end() { vec![] } else { self.lines()? }),
            "TRACE" => Stmt::Trace(true),
            "UNTRACE" => Stmt::Trace(false),
            "BYE" | "CON" | "CONTINUE" | "EDIT" | "LIST" | "NEW" | "NUM" | "NUMBER" | "OLD"
            | "RES" | "RESEQUENCE" | "RUN" | "SAVE" => return Err("CAN'T DO THAT"),
            _ => return Err(BAD),
        })
    }
}

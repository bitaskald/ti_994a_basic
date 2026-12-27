//! Command mode: entering and editing program lines, and the commands.

use crate::files::{io_error, path};
use crate::interp::{Interp, Stop, R};
use crate::lexer::{lex, unlex, Tok, BAD};
use crate::parser::line_number;
use crate::screen::Output;
use std::collections::BTreeMap;
use std::time::Duration;

type Program = BTreeMap<u16, Vec<Tok>>;

fn listing(n: u16, toks: &[Tok]) -> Vec<u8> {
    let mut s = format!("{n} ").into_bytes();
    s.extend(unlex(toks));
    s
}

/// Split "100 PRINT" into its line number and the rest.
fn numbered(line: &[u8]) -> Result<(u16, &[u8]), &'static str> {
    let line = line.trim_ascii();
    let n = line.iter().position(|c| !c.is_ascii_digit()).unwrap_or(line.len());
    if n == 0 {
        return Err(BAD);
    }
    let num = line_number(&String::from_utf8_lossy(&line[..n]))?;
    Ok((num, line[n..].trim_ascii_start()))
}

/// Parse program text; errors give the 1-based line of the file.
pub fn parse_program(text: &[u8]) -> Result<Program, (usize, &'static str)> {
    let mut p = Program::new();
    let text = text.strip_prefix(b"\xef\xbb\xbf").unwrap_or(text);
    for (i, line) in text.split(|&c| c == b'\n').enumerate() {
        let line = line.strip_suffix(b"\r").unwrap_or(line);
        if line.trim_ascii().is_empty() {
            continue;
        }
        let at = |e| (i + 1, e);
        let (n, rest) = numbered(line).map_err(at)?;
        p.insert(n, lex(rest).map_err(at)?);
    }
    Ok(p)
}

/// "100", "100-", "-200", "100-200" from tokens, as LIST takes them.
fn range(toks: &[Tok]) -> R<(u16, u16)> {
    let num = |t: &Tok| match t {
        Tok::Num(s) => line_number(s).map_err(Stop::from),
        _ => Err(BAD.into()),
    };
    let dash = Tok::Op(b'-');
    Ok(match toks {
        [] => (0, u16::MAX),
        [a] => (num(a)?, num(a)?),
        [a, d] if *d == dash => (num(a)?, u16::MAX),
        [d, b] if *d == dash => (0, num(b)?),
        [a, d, b] if *d == dash => (num(a)?, num(b)?),
        _ => return Err(BAD.into()),
    })
}

/// "start,increment", both optional and defaulting to 100,10.
fn pair(toks: &[Tok]) -> R<(u16, u16)> {
    let (mut v, mut i) = ([100, 10], 0);
    for t in toks {
        match t {
            Tok::Op(b',') if i == 0 => i = 1,
            Tok::Num(s) => v[i] = line_number(s)?,
            _ => return Err(BAD.into()),
        }
    }
    Ok((v[0], v[1]))
}

/// The file name after OLD, LOAD or SAVE: quoted, or the rest of the line.
fn file_command(line: &[u8]) -> Option<(bool, &[u8])> {
    let n = line.iter().position(|c| !c.is_ascii_alphabetic())?;
    let save = match line[..n].to_ascii_uppercase().as_slice() {
        b"OLD" | b"LOAD" => false,
        b"SAVE" => true,
        _ => return None,
    };
    if !matches!(line[n], b' ' | b'"') {
        return None;
    }
    let arg = line[n..].trim_ascii();
    let arg = arg.strip_prefix(b"\"").map_or(arg, |a| a.strip_suffix(b"\"").unwrap_or(a));
    Some((save, arg))
}

impl Interp {
    pub fn repl(&mut self, autorun: bool) {
        let mut history: Vec<Vec<u8>> = Vec::new();
        let mut init = Vec::new();
        let mut auto: Option<(u16, u16)> = None; // NUMBER mode: next line, step
        let mut leaving = false; // Ctrl-C at an empty prompt, once
        let mut startup = autorun.then(|| b"RUN".to_vec());
        loop {
            // The prompt sits in the margin, left of the 28 print columns.
            self.screen.cells[crate::screen::ROWS - 1][1] = b'>';
            if let Some((n, _)) = auto {
                init = self.line_text(n);
            }
            let got = match startup.take() {
                Some(cmd) => {
                    self.screen.print(&cmd);
                    self.screen.newline();
                    Ok((cmd, 13))
                }
                None => self.readline(std::mem::take(&mut init), Some(&history)),
            };
            let (line, key) = match got {
                Ok(x) => x,
                Err(Stop::Quit) => return,
                Err(_) => {
                    auto = None;
                    continue;
                }
            };
            if key == 2 {
                // Ctrl-C abandons a line; twice at an empty prompt, it exits.
                auto = None;
                if line.is_empty() {
                    if leaving {
                        return;
                    }
                    leaving = true;
                    self.screen.println("CTRL-C AGAIN TO EXIT");
                }
                continue;
            }
            leaving = false;
            let text = line.trim_ascii();
            if text.is_empty() {
                auto = None;
                continue;
            }
            let result = if text[0].is_ascii_digit() {
                self.enter(text, key, &mut auto, &mut init)
            } else {
                auto = None;
                if history.last().map(|h| h.as_slice()) != Some(text) {
                    history.push(text.to_vec());
                }
                self.command(text, &mut auto, &mut init)
            };
            match result {
                Ok(()) => {}
                Err(Stop::Quit) => return,
                Err(e) => {
                    auto = None;
                    if self.screen.col > 0 {
                        self.screen.newline();
                    }
                    if let Stop::Err(m) = e {
                        self.screen.println(&format!("* {m}"));
                    }
                    self.screen.newline();
                }
            }
        }
    }

    fn line_text(&self, n: u16) -> Vec<u8> {
        match self.program.get(&n) {
            Some(t) => listing(n, t),
            None => format!("{n} ").into_bytes(),
        }
    }

    /// Store, delete, or step between numbered lines.
    fn enter(&mut self, text: &[u8], key: u16, auto: &mut Option<(u16, u16)>, init: &mut Vec<u8>) -> R<()> {
        let (n, rest) = numbered(text)?;
        if rest.is_empty() {
            if key != 13 {
                if self.program.contains_key(&n) {
                    *init = self.line_text(n);
                    return Ok(());
                }
                return Err("BAD LINE NUMBER".into());
            }
            if auto.take().is_none() && self.program.remove(&n).is_some() {
                self.reset();
            }
            return Ok(());
        }
        let toks = lex(rest)?;
        if self.program.get(&n) != Some(&toks) {
            self.program.insert(n, toks);
            self.reset();
        }
        let next = match key {
            10 => self.program.range(n + 1..).next(),
            11 => self.program.range(..n).next_back(),
            _ => None,
        };
        if let Some((&m, _)) = next {
            *init = self.line_text(m);
        }
        if key != 13 {
            *auto = None;
        } else if let Some((_, step)) = *auto {
            *auto = n.checked_add(step).filter(|&m| m <= 32767).map(|m| (m, step));
        }
        Ok(())
    }

    fn command(&mut self, text: &[u8], auto: &mut Option<(u16, u16)>, init: &mut Vec<u8>) -> R<()> {
        if let Some((save, name)) = file_command(text) {
            return if save { self.save(name) } else { self.old(name) };
        }
        let toks = lex(text)?;
        let args = &toks[1..];
        let Tok::Kw(word) = toks[0] else { return self.immediate(&toks) };
        match word {
            "BYE" => return Err(Stop::Quit),
            "NEW" if args.is_empty() => {
                self.program.clear();
                self.forget_breaks();
                self.reset();
                self.banner();
            }
            "RUN" => {
                let from = match args {
                    [] => None,
                    [Tok::Num(n)] => Some(line_number(n)?),
                    _ => return Err(BAD.into()),
                };
                self.run(from)?;
            }
            "CON" | "CONTINUE" if args.is_empty() => self.resume()?,
            "LIST" => self.list(range(args)?)?,
            "NUM" | "NUMBER" => *auto = Some(pair(args)?),
            "RES" | "RESEQUENCE" => {
                let (start, step) = pair(args)?;
                self.program = resequence(&self.program, start, step)?;
                self.forget_breaks();
                self.reset();
            }
            "EDIT" => match args {
                [Tok::Num(n)] if self.program.contains_key(&line_number(n)?) => {
                    *init = self.line_text(line_number(n)?);
                }
                _ => return Err("BAD LINE NUMBER".into()),
            },
            "OLD" | "SAVE" => return Err(BAD.into()),
            _ => {
                self.immediate(&toks)?;
                if self.screen.col > 0 {
                    self.screen.newline();
                }
                if matches!(word, "PRINT" | "DISPLAY") {
                    self.screen.newline();
                }
            }
        }
        Ok(())
    }

    pub fn banner(&mut self) {
        self.screen.clear();
        self.screen.println("TI BASIC READY");
        self.screen.newline();
    }

    fn list(&mut self, (from, to): (u16, u16)) -> R<()> {
        if self.program.is_empty() {
            return Err("CAN'T DO THAT".into());
        }
        if from > to {
            return Err("BAD LINE NUMBER".into());
        }
        for (&n, toks) in self.program.range(from..=to) {
            self.screen.print(&listing(n, toks));
            self.screen.newline();
            // Scroll at a readable pace, and let Ctrl-C stop it.
            if let Some(t) = &mut self.term {
                t.render_if_due(&mut self.screen);
                t.pump(Duration::ZERO, true);
                std::thread::sleep(Duration::from_millis(20));
                if t.quit {
                    return Err(Stop::Quit);
                }
                if std::mem::take(&mut t.brk) {
                    break;
                }
            }
        }
        Ok(())
    }

    fn save(&mut self, name: &[u8]) -> R<()> {
        if self.program.is_empty() {
            return Err("CAN'T DO THAT".into());
        }
        let mut text = Vec::new();
        for (&n, t) in &self.program {
            text.extend(listing(n, t));
            text.push(b'\n');
        }
        std::fs::write(path(name), text).map_err(|e| self.explain(6, e))
    }

    pub fn old(&mut self, name: &[u8]) -> R<()> {
        let text = std::fs::read(path(name)).map_err(|e| self.explain(5, e))?;
        // Parse everything first so a bad file leaves the program alone.
        match parse_program(&text) {
            Ok(p) => {
                self.program = p;
                self.forget_breaks();
                self.reset();
                Ok(())
            }
            Err((line, m)) => {
                self.screen.println(&format!("FILE LINE {line}:"));
                Err(m.into())
            }
        }
    }

    fn explain(&mut self, op: u8, e: std::io::Error) -> Stop {
        self.screen.println(&e.to_string());
        io_error(op, 7)
    }
}

fn resequence(old: &Program, start: u16, step: u16) -> R<Program> {
    let mut map = BTreeMap::new();
    let mut n = start as usize;
    for &k in old.keys() {
        if n > 32767 {
            return Err("BAD LINE NUMBER".into());
        }
        map.insert(k, n as u16);
        n += step as usize;
    }
    let mut out = Program::new();
    for (k, toks) in old {
        let mut toks = toks.clone();
        let mut reference = false; // are numbers here line numbers?
        let mut go = false;
        for t in &mut toks {
            match t {
                Tok::Kw(w) => {
                    reference = matches!(*w, "GOTO" | "GOSUB" | "THEN" | "ELSE" | "RESTORE" | "BREAK" | "UNBREAK")
                        || go && matches!(*w, "TO" | "SUB");
                    go = *w == "GO";
                }
                Tok::Num(s) if reference => {
                    // The console marks a missing target with 32767.
                    let to = line_number(s).ok().and_then(|n| map.get(&n)).unwrap_or(&32767);
                    *s = to.to_string();
                }
                Tok::Op(b',') => {}
                _ => reference = false,
            }
        }
        out.insert(map[k], toks);
    }
    Ok(out)
}

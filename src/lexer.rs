//! Program lines are kept as tokens, as on the console; LIST and SAVE turn
//! them back into text.

pub const BAD: &str = "INCORRECT STATEMENT";

#[derive(Clone, Debug, PartialEq)]
pub enum Tok {
    Kw(&'static str),
    Name(String),
    Num(String),
    Str(Vec<u8>),
    /// The untouched text after REM or DATA.
    Raw(Vec<u8>),
    Op(u8),
}

const KEYWORDS: &[&str] = &[
    "APPEND", "BASE", "BREAK", "BYE", "CALL", "CLOSE", "CON", "CONTINUE", "DATA", "DEF", "DELETE",
    "DIM", "DISPLAY", "EDIT", "ELSE", "END", "FIXED", "FOR", "GO", "GOSUB", "GOTO", "IF", "INPUT",
    "INTERNAL", "LET", "LIST", "NEW", "NEXT", "NUM", "NUMBER", "OLD", "ON", "OPEN", "OPTION",
    "OUTPUT", "PERMANENT", "PRINT", "RANDOMIZE", "READ", "REC", "RELATIVE", "REM", "RES",
    "RESEQUENCE", "RESTORE", "RETURN", "RUN", "SAVE", "SEQUENTIAL", "STEP", "STOP", "SUB", "THEN",
    "TO", "TRACE", "UNBREAK", "UNTRACE", "UPDATE", "VARIABLE",
];

pub const FUNCTIONS: &[&str] = &[
    "ABS", "ASC", "ATN", "CHR$", "COS", "EOF", "EXP", "INT", "LEN", "LOG", "POS", "RND", "SEG$",
    "SGN", "SIN", "SQR", "STR$", "TAB", "TAN", "VAL",
];

fn name_char(c: u8) -> bool {
    c.is_ascii_alphabetic() || matches!(c, b'@' | b'[' | b']' | b'\\' | b'_')
}

pub fn lex(s: &[u8]) -> Result<Vec<Tok>, &'static str> {
    let mut out = Vec::new();
    let mut i = 0;
    while i < s.len() {
        let c = s[i];
        let start = i;
        if c == b' ' || c == b'\t' {
            i += 1;
        } else if name_char(c) {
            while i < s.len() && (name_char(s[i]) || s[i].is_ascii_digit()) {
                i += 1;
            }
            if s.get(i) == Some(&b'$') {
                i += 1;
            }
            let w = String::from_utf8_lossy(&s[start..i]).to_ascii_uppercase();
            if let Some(k) = KEYWORDS.iter().chain(FUNCTIONS).find(|k| **k == w) {
                out.push(Tok::Kw(k));
                if *k == "REM" || *k == "DATA" {
                    out.push(Tok::Raw(s[i..].to_vec()));
                    return Ok(out);
                }
            } else if w.len() > 15 {
                // TI BASIC itself defines names as at most 15 characters.
                return Err("BAD NAME");
            } else {
                out.push(Tok::Name(w));
            }
        } else if c.is_ascii_digit() || c == b'.' {
            while i < s.len() && s[i].is_ascii_digit() {
                i += 1;
            }
            if s.get(i) == Some(&b'.') {
                i += 1;
                while i < s.len() && s[i].is_ascii_digit() {
                    i += 1;
                }
            }
            if matches!(s.get(i), Some(b'E' | b'e')) {
                let sign = matches!(s.get(i + 1), Some(b'+' | b'-')) as usize;
                if s.get(i + 1 + sign).is_some_and(|c| c.is_ascii_digit()) {
                    i += 1 + sign;
                    while i < s.len() && s[i].is_ascii_digit() {
                        i += 1;
                    }
                }
            }
            if &s[start..i] == b"." {
                return Err(BAD);
            }
            out.push(Tok::Num(String::from_utf8_lossy(&s[start..i]).to_ascii_uppercase()));
        } else if c == b'"' {
            let (text, next) = quoted(s, i).ok_or(BAD)?;
            out.push(Tok::Str(text));
            i = next;
        } else if b"+-*/^&=<>(),;:#".contains(&c) {
            out.push(Tok::Op(c));
            i += 1;
        } else {
            return Err(BAD);
        }
    }
    Ok(out)
}

/// Read a quoted string at `i`, returning its text and the index after it.
pub fn quoted(s: &[u8], mut i: usize) -> Option<(Vec<u8>, usize)> {
    let mut text = Vec::new();
    i += 1;
    loop {
        match *s.get(i)? {
            b'"' if s.get(i + 1) == Some(&b'"') => {
                text.push(b'"');
                i += 2;
            }
            b'"' => return Some((text, i + 1)),
            c => {
                text.push(c);
                i += 1;
            }
        }
    }
}

pub fn unlex(toks: &[Tok]) -> Vec<u8> {
    let mut out: Vec<u8> = Vec::new();
    // `word`: the last token would run into a following name or number.
    // `space`: the last token was a keyword and wants a space after it.
    let (mut word, mut space) = (false, false);
    for t in toks {
        let is_word = !matches!(t, Tok::Op(_) | Tok::Raw(_));
        let keyword = matches!(t, Tok::Kw(k) if !FUNCTIONS.contains(k));
        let after_paren = keyword && out.last() == Some(&b')');
        let tight = matches!(t, Tok::Op(b',' | b')') | Tok::Raw(_));
        if (is_word && word) || after_paren || (space && !tight) {
            out.push(b' ');
        }
        match t {
            Tok::Kw(k) => out.extend(k.bytes()),
            Tok::Name(s) | Tok::Num(s) => out.extend(s.bytes()),
            Tok::Str(s) => {
                out.push(b'"');
                for &c in s {
                    out.push(c);
                    if c == b'"' {
                        out.push(b'"');
                    }
                }
                out.push(b'"');
            }
            Tok::Raw(s) => out.extend(s),
            Tok::Op(c) => out.push(*c),
        }
        word = is_word;
        space = keyword;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn listing_round_trips() {
        for s in [
            "FOR I=1 TO 10 STEP -2", "PRINT \"SAY \"\"HI\"\"\";A$:TAB(3);1.5E+10",
            "IF (A=1)*(B>2)THEN 100 ELSE 200", "REM  keep  This", "DATA 1,two,\"3,4\"",
            "CALL HCHAR(1,2,42,X)", "GO TO 100", "OPEN #1:\"X\",DISPLAY ,OUTPUT", "PRINT",
        ] {
            let toks = lex(s.as_bytes()).unwrap();
            let text = unlex(&toks);
            assert_eq!(lex(&text).unwrap(), toks, "{s}");
        }
        assert_eq!(unlex(&lex(b"for i=1 to 10").unwrap()), b"FOR I=1 TO 10");
        assert_eq!(unlex(&lex(b"print\"x\";a").unwrap()), b"PRINT \"x\";A");
        assert!(lex(b"PRINT \"X").is_err());
    }
}

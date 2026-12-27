mod files;
mod font;
mod graphics;
mod interp;
mod lexer;
mod num;
mod parser;
mod repl;
mod screen;
mod shot;
mod term;
#[cfg(test)]
mod tests;

use interp::{Interp, Stop};
use std::os::unix::ffi::OsStrExt;

const USAGE: &str = "\
usage: ti-basic [--kitty] [--run] [--speed N] [FILE]
       ti-basic --screenshot PNG [--scale N] [--transparent] [--input LINE]... FILE

  FILE       load this BASIC program (ASCII text) at startup
  --kitty    draw real pixels with the kitty graphics protocol, not braille
  --run      run it immediately
  --speed N  execute at most N statements per second (default: no limit)

  --screenshot PNG  run FILE with no terminal and write its screen to PNG: as
                    it is when the program first looks for a key and finds
                    none, or when it ends
  --scale N         screenshot pixels per TI pixel (default 1)
  --transparent     leave the backdrop out of the screenshot instead of
                    painting it
  --input LINE      a line for the program's INPUT statements; give one for
                    each, in order";

fn main() {
    let (mut kitty, mut run, mut speed, mut file) = (false, false, None, None);
    let (mut shot, mut scale, mut clear, mut input) = (None, 1usize, false, Vec::new());
    let mut args = std::env::args_os().skip(1);
    let fail = |m: &str| -> ! {
        eprintln!("ti-basic: {m}");
        std::process::exit(1)
    };
    while let Some(a) = args.next() {
        match a.to_str() {
            Some("-h" | "--help") => return println!("{USAGE}"),
            Some("--kitty") => kitty = true,
            Some("--run") => run = true,
            Some("--speed") => {
                let n = args.next().and_then(|s| s.to_str()?.parse::<f64>().ok());
                match n.filter(|n| *n >= 0.01 && n.is_finite()) {
                    Some(n) => speed = Some(n),
                    None => fail("--speed needs a positive number"),
                }
            }
            Some("--screenshot") => match args.next() {
                Some(f) => shot = Some(std::path::PathBuf::from(f)),
                None => fail("--screenshot needs a file name"),
            },
            Some("--scale") => match args.next().and_then(|s| s.to_str()?.parse::<usize>().ok()).filter(|n| *n > 0) {
                Some(n) => scale = n,
                None => fail("--scale needs a whole number, 1 or more"),
            },
            Some("--transparent") => clear = true,
            Some("--input") => match args.next() {
                Some(line) => input.push(line.as_bytes().to_vec()),
                None => fail("--input needs a line of text"),
            },
            Some(s) if s.starts_with('-') => fail(&format!("unknown option {s}\n{USAGE}")),
            _ if file.is_some() => fail("only one FILE may be given"),
            _ => file = Some(a),
        }
    }
    if let Some(png) = shot {
        if kitty || run || speed.is_some() {
            fail("--screenshot runs the program by itself; --kitty, --run and --speed do not apply");
        }
        let Some(f) = file else { fail("--screenshot needs a program FILE") };
        if let Err(m) = screenshot(f.as_bytes(), &png, scale, clear, input) {
            fail(&m);
        }
        return;
    }
    if scale != 1 || clear || !input.is_empty() {
        fail("--scale, --transparent and --input go with --screenshot");
    }
    let term = term::Term::open(kitty).unwrap_or_else(|e| fail(&e));
    let mut ti = Interp::new(Some(term));
    ti.speed = speed;
    ti.banner();
    if let Some(f) = file {
        if let Err(Stop::Err(m)) = ti.old(f.as_bytes()) {
            ti.screen.println(&format!("* {m}"));
            run = false;
        }
    }
    ti.repl(run);
    ti.reset(); // flush and close files
}

/// Run a program with no terminal and save its screen.
fn screenshot(file: &[u8], png: &std::path::Path, scale: usize, clear: bool, input: Vec<Vec<u8>>) -> Result<(), String> {
    let mut ti = Interp::new(None);
    ti.stop_at_key = true;
    if let Err(Stop::Err(m)) = ti.old(file) {
        return Err(format!("{}: {m}", String::from_utf8_lossy(file)));
    }
    ti.script = input.into();
    ti.repl(true);
    let unused = ti.script.len();
    ti.reset(); // flush and close files
    if let Some(m) = &ti.last_error {
        return Err(format!("the program stopped: {}", m.trim_start_matches("* ")));
    }
    if ti.input_ran_out {
        return Err("the program asked for more input than --input gave".into());
    }
    if unused > 0 {
        return Err(format!("{unused} --input line(s) were never asked for"));
    }
    let frame = ti.last_frame.as_ref().ok_or("the program did not run")?;
    shot::save(frame, png, scale, clear)
}

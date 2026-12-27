//! Whole-interpreter tests, driven through command mode without a terminal.

use crate::interp::Interp;
use crate::screen::{COLS, ROWS};

fn session(input: &str) -> Interp {
    let mut ti = Interp::new(None);
    ti.banner();
    ti.script = input.lines().map(|l| l.trim_start().as_bytes().to_vec()).collect();
    ti.repl(false);
    ti
}

fn rows(ti: &Interp) -> Vec<String> {
    ti.screen.cells.iter().map(|r| String::from_utf8_lossy(r).trim_end().to_string()).collect()
}

/// Run a session and require these lines to appear, in order.
fn expect(input: &str, want: &[&str]) {
    let got = rows(&session(input));
    let mut it = got.iter();
    for w in want {
        assert!(it.any(|l| l.trim_start() == *w), "missing {w:?} in {got:#?}");
    }
}

#[test]
fn printing() {
    expect("PRINT 1;-2;\"X\";3", &["1 -2 X 3"]);
    expect("PRINT 1,2\nPRINT TAB(5);\"A\":\"B\"", &["1             2", "A", "B"]);
    expect("PRINT 1/0", &["* WARNING:", "NUMBER TOO BIG", "9.99999E+**"]);
    expect("PRINT -3^2;2^3^2;2/-4*2;(1=1)+(\"A\"<\"B\")", &["-9  64 -1 -2"]);
}

#[test]
fn rnd_matches_the_console() {
    expect("10 PRINT RND:RND\nRUN", &[".5291877823", ".3913360723"]);
}

#[test]
fn control_flow() {
    expect(
        "10 FOR I=1 TO 3
         20 FOR J=2 TO 1
         30 PRINT \"NEVER\"
         40 NEXT J
         50 GOSUB 100
         60 NEXT I
         70 PRINT I
         80 STOP
         100 ON I GOTO 110,120,130
         110 PRINT \"ONE\"
         115 RETURN
         120 PRINT \"TWO\"
         125 RETURN
         130 IF I=3 THEN 140 ELSE 110
         140 PRINT \"THREE\"
         150 RETURN
         RUN",
        &["ONE", "TWO", "THREE", "4", "** DONE **"],
    );
}

#[test]
fn data_arrays_functions() {
    expect(
        "10 OPTION BASE 1
         20 DIM A$(3,2)
         30 DEF SQ(X)=X*X
         40 DEF T=SQ(3)+SQ(SQ(2))
         50 READ A$(3,2),N,B$
         60 PRINT A$(3,2);N;B$;T;\"[\";A$(1,1);\"]\"
         70 RESTORE 90
         80 READ B$
         90 DATA \"A, B\", 7 , PLAIN TEXT
         100 PRINT B$:SEG$(\"HELLO\",2,3);POS(\"HELLO\",\"L\",1);LEN(\"ABC\")
         110 PRINT A$(4,1)
         RUN",
        &["A, B 7 PLAIN TEXT 25 []", "A, B", "ELL 3  3", "* BAD SUBSCRIPT IN 110"],
    );
}

#[test]
fn input_retries() {
    expect(
        "10 INPUT \"N,S? \":N,S$\n20 PRINT N*2;S$\nRUN\nX,Y\n21,\"A,B\"",
        &["N,S? X,Y", "* WARNING:", "INPUT ERROR IN 10", "TRY AGAIN: 21,\"A,B\"", "42 A,B"],
    );
}

#[test]
fn errors() {
    expect("10 GOTO 5\nRUN", &["* BAD LINE NUMBER IN 10"]);
    expect("10 PRINT (1\nRUN", &["* INCORRECT STATEMENT IN 10"]);
    expect("10 A=\"X\"\nRUN", &["* STRING-NUMBER MISMATCH IN", "10"]);
    expect("10 FOR I=1 TO 2\nRUN", &["* FOR-NEXT ERROR"]);
    expect("10 DEF F(X)=F(X)\n20 PRINT F(1)\nRUN", &["* MEMORY FULL IN 20"]);
    expect("GOTO 10", &["* CAN'T DO THAT"]);
    expect("10 A(1)=1\n20 A=2\nRUN", &["* NAME CONFLICT IN 20"]);
}

#[test]
fn break_and_continue() {
    expect(
        "10 X=5\n20 BREAK\n30 PRINT X\nRUN\nX=6\nCON",
        &["* BREAKPOINT AT 20", ">X=6", "6", "** DONE **"],
    );
    expect("10 X=5\n20 PRINT X\nBREAK 20\nRUN\nCON", &["* BREAKPOINT AT 20", "5", "** DONE **"]);
}

#[test]
fn resequencing() {
    expect(
        "5 IF A THEN 7 ELSE 6\n6 GO TO 99\n7 ON A GOSUB 5,6\n8 PRINT 5\nRES 100,10\nLIST",
        &["100 IF A THEN 120 ELSE 110", "110 GO TO 32767", "120 ON A GOSUB 100,110", "130 PRINT 5"],
    );
}

#[test]
fn graphics_state() {
    // Colors reset when a program ends, so look from immediate mode.
    let ti = session(
        "CALL CLEAR\nCALL CHAR(128,\"FF818181\")\nCALL COLOR(13,7,16)\nCALL HCHAR(1,31,128,4)
         CALL VCHAR(5,3,384,2)\nCALL GCHAR(1,32,X)",
    );
    assert_eq!(ti.screen.patterns[128], [0xff, 0x81, 0x81, 0x81, 0, 0, 0, 0]);
    assert_eq!(ti.screen.colors[128 / 8], (7, 16));
    assert_eq!(ti.screen.cells.len() * ti.screen.cells[0].len(), ROWS * COLS);
}

#[test]
fn save_and_load() {
    let dir = std::env::temp_dir().join(format!("ti-basic-test-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let f = dir.join("Mixed Case.bas");
    let d = dir.join("data.txt");
    let (f, d) = (f.display(), d.display());
    expect(
        &format!("10 print \"hi \"\"x\"\"\"\n20 REM  Keep\nSAVE \"{f}\"\nNEW\nOLD {f}\nLIST\nRUN\nOLD {f}x\nLIST 20"),
        &["10 PRINT \"hi \"\"x\"\"\"", "20 REM  Keep", "hi \"x\"", "* I/O ERROR 57", "20 REM  Keep"],
    );
    assert_eq!(std::fs::read_to_string(dir.join("Mixed Case.bas")).unwrap(), "10 PRINT \"hi \"\"x\"\"\"\n20 REM  Keep\n");
    expect(
        &format!(
            "10 OPEN #1:\"{d}\",OUTPUT\n20 PRINT #1:\"A\";1\n30 PRINT #1:\"B\"\n40 CLOSE #1
             50 OPEN #2:\"{d}\",INPUT\n60 IF EOF(2) THEN 100\n70 INPUT #2:X$\n80 PRINT X$\n90 GOTO 60\n100 CLOSE #2\nRUN"
        ),
        &["A 1", "B", "** DONE **"],
    );
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn sustained_use() {
    // Deep nesting, long lines, many strings and GOSUBs: no hidden ceilings.
    let deep = format!("PRINT {}7{}", "(".repeat(50_000), ")".repeat(50_000));
    let mut ti = Interp::new(None);
    ti.script = [deep.into_bytes()].into();
    ti.repl(false);
    assert!(rows(&ti).iter().any(|l| l.trim() == "7"));
    expect(
        "10 N=N+1\n20 A$=STR$(N)&\"X\"\n30 IF N=200000 THEN 50\n40 GOSUB 10\n50 PRINT N;A$\nRUN",
        &["200000 200000X", "** DONE **"],
    );
    expect(
        "10 A$=\"0123456789\"\n20 FOR I=1 TO 5\n30 A$=A$&A$\n40 NEXT I\n50 PRINT LEN(A$)\nRUN",
        &["* WARNING:", "STRING TRUNCATED IN 30", "255"],
    );
}

/// What `--screenshot` relies on: a program waiting for a key stops there with
/// its screen kept, and starved input and errors are told apart from that.
#[test]
fn headless_runs_report_how_they_stopped() {
    let run = |text: &str, input: &[&str]| {
        let mut ti = Interp::new(None);
        ti.stop_at_key = true;
        ti.program = crate::repl::parse_program(text.as_bytes()).unwrap();
        ti.script = std::iter::once("RUN").chain(input.iter().copied()).map(|l| l.as_bytes().to_vec()).collect();
        ti.repl(false);
        ti
    };
    let waiting = "10 CALL CLEAR\n20 CALL SCREEN(16)\n30 CALL HCHAR(2,3,65)\n40 CALL KEY(0,K,S)\n50 IF S<1 THEN 40\n";
    let ti = run(waiting, &[]);
    let frame = ti.last_frame.as_ref().expect("stopped at the key wait");
    assert_eq!((frame.cells[1][2], frame.backdrop, frame.colors[8]), (65, 16, (2, 1)));
    assert!(!ti.input_ran_out && ti.last_error.is_none());

    let ti = run("10 INPUT A\n20 PRINT A\n", &["7"]);
    assert!(!ti.input_ran_out && ti.last_error.is_none());
    assert!(rows(&ti).iter().any(|l| l.trim() == "7"));
    assert!(run("10 INPUT A\n20 INPUT B\n", &["7"]).input_ran_out);

    let ti = run("10 GOTO 99\n", &[]);
    assert_eq!(ti.last_error.as_deref(), Some("* BAD LINE NUMBER IN 10"));
    // Without the switch a key poll finds nothing and the program goes on.
    let mut ti = Interp::new(None);
    ti.program = crate::repl::parse_program(b"10 CALL KEY(0,K,S)\n20 PRINT S\n").unwrap();
    ti.script = [b"RUN".to_vec()].into();
    ti.repl(false);
    assert!(rows(&ti).iter().any(|l| l.trim() == "0"));
}

# ti-basic

The TI-99/4A's built-in TI BASIC, in a terminal. It is an interpreter, not a
machine emulator: no ROMs are needed, and programs are not limited to 16K.

    cargo build --release
    target/release/ti-basic [--kitty] [--run] [--speed N] [FILE]
    target/release/ti-basic --screenshot PNG [--scale N] [--transparent] [--input LINE]... FILE

`--speed N` caps execution at N statements per second. Without it programs run
as fast as the host allows, so games and delay loops written for the console
will race; a few hundred is a sensible starting point.

## Screen

The 256x192 screen is drawn with 2x4-dot braille characters, so it needs a
terminal of 128x48 cells. At startup the program asks the terminal for exactly
that size. If the terminal stays larger, the picture is centered in a border of
the backdrop color; if it stays smaller, the program explains and exits. The
original size is restored on exit. kitty honors the request only with
`allow_remote_control yes` in `kitty.conf`.

With `--kitty` the screen is drawn as real pixels through the kitty graphics
protocol. Each combination of character pattern and colors is sent once as a
small image and reused in every cell that shows it, and the 32x24 tiles are
sized to fill the window. There is no 128x48 minimum (256x192 pixels will do)
and the window is not resized. It needs a terminal with that protocol, and does
not work inside tmux.

As in TI BASIC, `CALL CHAR` defines the 8x8 patterns of codes 32-159, and
`CALL COLOR` sets foreground and background for each *set of eight* codes
(sets 1-16), not for single characters. Color 1 is transparent.

## Screenshots

`--screenshot PNG` runs a program with no terminal and writes its screen to a
PNG file: as it is the first time the program looks for a key and finds none,
which is where a program waits to be looked at, or else as it is when the
program ends. `--scale N` makes each TI pixel N pixels square. `--transparent`
leaves the backdrop out, so the picture takes the color of the page it is put
on. Each `--input LINE` answers one `INPUT` statement, in order:

    target/release/ti-basic --screenshot plot.png --scale 2 \
        --input -20 --input 20 --input "XSX/" examples/plot.bas

It fails, and writes nothing, if the program stops with an error, asks for
more input than was given, or leaves input unused.

## Loading and saving

    SAVE file.bas        OLD file.bas  (or LOAD file.bas)

Files are plain text, one numbered line each, as `LIST` shows them. Names are
used exactly as typed; quotes are optional and `~/` works. `SAVE` overwrites.
A file that fails to parse leaves the program in memory alone.

## Keys

| Key | Does |
| --- | --- |
| Ctrl-C (F4) | CLEAR: break a program, abandon a line; twice at an empty prompt, exit |
| Ctrl-Z | suspend to the shell; `fg` resumes |
| Up / Down | recall commands; after a line number, edit that line and its neighbors |
| Left, Right, Home, End, Backspace, Delete | edit |
| Insert | toggle overtyping |
| Ctrl-U (F3) | erase the line |
| F1-F10 | FCTN 1-0, for `CALL KEY` |
| Arrows, Tab | joystick 1 and its fire button |

`BYE` also leaves. In terminals with kitty's keyboard protocol, `CALL KEY` and
`CALL JOYST` see keys held and released exactly; elsewhere a key counts as held
for about a tenth of a second after each character arrives.

## Numbers

Values are stored in the console's 8-byte radix-100 format, with its 13-14 digit
precision, 1E-128 to 9.9999999999999E+127 range, and print rules. Arithmetic is
done in that format; SIN, LOG and the like are computed in binary and rounded to
it, so their last digit may differ from the ROM's. RND uses the console's
generator: without RANDOMIZE, the first value is .5291877823.

## Differences from the console

- `CALL SOUND` is silent but keeps time.
- Files (`OPEN` and so on) are sequential DISPLAY text files. INTERNAL and
  RELATIVE files give `I/O ERROR 02`.
- `CALL KEY` unit 4 (Pascal) behaves like unit 5, and joystick 2 is always idle.
- Typing inserts rather than overtypes, and lines may be any length.

## Pictures

`examples/sphere.bas` and `examples/plot.bas` are the two programs from the
essay "128 Characters in Search of a Bitmap": a shaded sphere in 12x12
redefined characters, and a function plotter that takes its function in
reverse Polish notation. The essay's image encoder, which fits a photograph
into the 128 characters TI BASIC can define and writes the BASIC program that
draws it, is at <https://github.com/bitaskald-blog/almost_a_bitmap_display>.
Its programs run here:

    target/release/ti-basic --kitty --run lincoln.bas

## License

Apache License 2.0; see `LICENSE`.

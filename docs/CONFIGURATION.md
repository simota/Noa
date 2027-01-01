# Noa Configuration Reference

This reference lists the config keys, values, and defaults accepted by the current `noa-config` implementation.
See [KEYBINDINGS.md](KEYBINDINGS.md) for the default keybinding table and action names.

## Load location and format

Noa reads `$XDG_CONFIG_HOME/noa/config` at startup. If `XDG_CONFIG_HOME` is unset, it falls back to
`~/.config/noa/config`. The old `config.toml` is not read for content; only a migration warning is shown.

The format is Ghostty-compatible line-oriented `key = value`. Blank lines and lines starting with `#`
(after leading whitespace is stripped) are ignored. The entire value can be wrapped in double quotes, but
escape sequences and trailing comments are not interpreted. An empty value (`key =`) resets the key to its
default; for a repeatable key it clears the entries so far (`config-file` needs a path). The reset applies within the config file: a command-line flag cannot clear what the file set.

```conf
# Window size is measured in terminal cells.
window-width = 100
window-height = 30
font-family = "Fira Code"
font-size = 15
theme = "Catppuccin Mocha"
```

If the same scalar key appears more than once, the last occurrence wins. `font-family*`,
`font-feature`, `font-variation*`, `keybind`, and `env` are repeatable and accumulate in the order they appear.
CLI options take precedence over the config file.

| Key | Accepted values | Default | Description |
|---|---|---|---|
| `config-file` | path, optionally prefixed with `?` | none | Includes another config file at this point: its keys apply where the include appears. Relative paths resolve against the including file's directory. With the `?` prefix a missing file is skipped silently; otherwise it shows a diagnostic. In double quotes the `?` is part of the name (`config-file = "?name"` requires the file `?name`). Repeatable. Include cycles, chains past the depth cap (10), and more than 256 included files are rejected with a diagnostic. Live reload also watches included files |

You can inspect the currently resolved configuration with:

```bash
noa +show-config
```

It prints every key, one `key = value` line each (an unset optional key prints an empty value,
and a repeatable key prints one line per entry), and the output is itself a valid config: read
back, it resolves to the same configuration. Two exceptions: `server-token` and `client-token`
print as `<redacted>`, and `config-file` is not printed, since includes are already merged in.
With `glassmorphism` on, `background-opacity` and `background-blur-radius` show the values the
level sets. Keyword values print in their first spelling in the tables below (for example
`macos-option-as-alt = false`, not `none`); the Settings panel writes the same spellings.

`noa +explain-config <name>` prints one option's row from the tables below (values, default,
description), or the command a keybind action runs. `--option=<name>` and `--keybind=<name>`
pin the lookup to one kind; a bare name tries options first.

When stdout is a terminal, both `+show-config` and `+explain-config` page their output through
`$NOA_PAGER`, else `$PAGER`, else `less` (Ghostty reads `$GHOSTTY_PAGER` instead of `$NOA_PAGER`).
The value is run as a single program name, without arguments. An empty value turns paging off,
as does `--no-pager`.

## Live reload

Noa watches the config file and applies edits at runtime. The idle poll is deliberately slow
(every **3 seconds**: it is the only wake-up an otherwise fully idle noa would keep forever),
and the latency-sensitive flows are expedited instead: the file is re-checked immediately when a
noa window **gains focus** (the "edited in another app, switched back" flow) and when the
settings panel **commits or undoes** a change. The one flow that rides the slow interval is
saving the config from *inside a focused noa pane* (e.g. editing it in `vim` in that very
window): the edit then applies within ≤3s (this was 500ms in earlier builds). Workaround when
that matters: briefly refocus the window, or use the settings UI.

## Deviations from Ghostty defaults

noa is a fidelity clone, so out-of-the-box behavior differences are kept rare, deliberate, and
listed here. Each key in the table has a config value that restores Ghostty parity.

| Key | noa default | Ghostty behavior | Why deviate | Restore parity |
|---|---|---|---|---|
| `cursor-stop-blinking-after` | `10` (seconds) | No such key — the cursor blinks forever | Intentional, benchmark-/idle-power-motivated: the eternal blink forces a redraw wake-up every 600ms, keeping idle CPU and context-switch rates measurably above terminals that quiesce (kitty stops after 15 idle seconds for the same reason). After 10s with no keyboard/IME input or output on the focused pane, the cursor settles solid and the blink timer disarms | `cursor-stop-blinking-after = 0` |
| `quick-terminal-screen` | `mouse` | Defaults to `main` | The global hotkey fires while noa is usually *not* the active app; `NSScreen.mainScreen` then degrades to the screen holding noa's existing window — the exact "opens on the wrong screen" bug the key exists to fix. The mouse screen follows where the user is actually looking | `quick-terminal-screen = main` |

Behavioral (non-key) deviation: the config-file [live reload](#live-reload) cadence. Ghostty
reloads on `reload_config` / its own file-watch cadence. No config value changes noa's cadence.

Behavioral (non-key) deviation: small mouse-wheel steps. On macOS Ghostty counts a wheel event of
less than one line as a whole line; noa adds the fractions up until they make a row.

Behavioral (non-key) deviation: where `config-file` takes effect. Ghostty loads included files
after the whole file that includes them, so a key after `config-file` cannot override an included
one; noa applies an included file's keys at the line of the include, so a later key does override
them (the `+list-themes` `w` flow relies on this order). To get Ghostty's result, put
`config-file` lines last.

## Window and session

| Key | Accepted values | Default | Description |
|---|---|---|---|
| `window-width` | integer `0..=65535` | `80` | Number of columns. Must be specified together with `window-height` in the config; rounded up to a minimum of `10` at resolution time |
| `window-height` | integer `0..=65535` | `24` | Number of rows. Must be specified together with `window-width` in the config; rounded up to a minimum of `4` at resolution time |
| `window-padding-x` | finite decimal `>= 0` | unspecified | Left/right padding. When unspecified, defaults to `24` physical px on the left and `16` on the right |
| `window-padding-y` | finite decimal `>= 0` | unspecified | Top/bottom padding. When unspecified, defaults to `0` physical px on top and `16` on the bottom |
| `window-padding-balance` | `false`, `true`, `equal` | `false` | Where each pane puts the space its whole cells leave over, after `window-padding-x/y`. `false` leaves it at the right and bottom; `equal` splits it evenly between opposite edges; `true` does the same but caps the top at half the explicit horizontal padding plus half a cell and moves the rest to the bottom. The row and column counts do not change |
| `window-save-state` | `default`, `never`, `always` | `default` | `default` and `always` save/restore; `never` disables it. Restores the window/tab/split **topology and cwd only** — terminal contents are governed separately by `scrollback-persist` below |
| `scrollback-persist` | `never`, `tail` | `never` | noa-specific key (no Ghostty analog). `tail` writes each pane's scrollback tail to `<data-dir>/noa/scrollback/` on quit and on idle checkpoints, and restores it on launch as a marked read-only **record region** above the live shell. `never` (the default) writes nothing and matches Ghostty, which restores no contents. Opt-in because persisting terminal output changes what a stolen disk yields — see [`docs/specs/scrollback-persistence.md`](specs/scrollback-persistence.md). Enabling it logs a warning naming what is now written to disk; turning it off (or setting `scrollback-persist-limit = 0`) deletes the existing records immediately rather than at the next launch. Requires `window-save-state` to be enabled: the reference that makes a snapshot restorable lives in the session file. Snapshot files are `0600` inside a `0700` directory and excluded from Time Machine; the alternate screen (vim/less), scratch terminals and remote panes are never persisted |
| `scrollback-persist-limit` | non-negative integer (bytes) | `1048576` | noa-specific key. Per-pane cap on persisted scrollback, measured on the **encoded payload before deflate**, so the file on disk is smaller. `0` persists nothing |
| `scrollback-persist-total-limit` | non-negative integer (bytes) | `67108864` | noa-specific key. Cap on the total on-disk size of all snapshots, enforced at launch against real file sizes; the least recently written panes are dropped first |
| `scrollback-persist-max-age-days` | non-negative integer (days) | `7` | noa-specific key. Bounds how long a snapshot **file** may sit untouched: files whose last write is older than this are discarded at launch. `0` never expires. It does not bound the age of the *content* — a pane you keep using is re-captured on every quit, carrying its restored record forward, so its file never ages out. Use `scrollback-persist-limit` to bound how much history a pane retains. Days, as a plain integer — noa's config has no unit-suffix syntax, so `7d` is rejected |
| `scrollback-persist-encrypt` | `true`, `false` | `false` | noa-specific key. Seals each snapshot with AES-256-GCM under a 256-bit key generated on first use and kept in the login keychain (non-syncable, so it never reaches iCloud). Off by default because it is a real trade, not a free win: **lose the keychain entry and the records are unreadable**. If the key cannot be obtained while this is on, noa declines to write rather than storing the record in the clear. Reading branches on the file itself, so turning it on or off does not orphan what is already stored |
| `confirm-quit` | `true`, `false` | `true` | Confirm before quitting the app. When two or more windows (tabs) run programs, the dialog offers to review them first, like Ghostty 1.4.0's "Review Windows": Enter steps through each such window asking to terminate it, `T` quits at once, Esc cancels |
| `resize-overlay` | `after-first`, `always`, `never` | `after-first` | Display of `cols × rows` during resize. `after-first` excludes only the initial layout |

If only one of `window-width` or `window-height` is set in the config, both are ignored and a diagnostic
is shown. The CLI flags `--cols` / `--rows` can each be specified independently.

## Launch: command, directory, environment

What a new local pane runs, where it starts, and which environment it gets. These keys are read
each time a pane is spawned, so after a [live reload](#live-reload) they apply to the panes
opened next; running panes keep what they started with. Remote (attached) panes are not affected.

| Key | Accepted values | Default | Description |
|---|---|---|---|
| `command` | program name or path, `direct:ARGS`, `shell:LINE`, or a command line | unset (your login shell) | What every new pane runs. A single word naming a shell (`sh`, `bash`, `zsh`, `fish`, `ksh`, `mksh`, `dash`, `tcsh`, `csh`, `nu`), by name or path, replaces the default shell and is still started as a login shell (`-l`) with shell integration: `command = /opt/homebrew/bin/fish`. Any other single word runs as is, with no arguments added: `command = tmux`; with `shell-integration = bash`, `zsh` or `fish` it is instead taken for a wrapper or renamed shell of that kind and started like one. A value with spaces runs through `/bin/sh -c`, as does `shell:LINE`: `command = tmux new -A -s main`. `direct:ARGS` splits on whitespace and runs the words as an argv, with no shell in between. A leading `~/` in the program path is expanded. Ghostty, on macOS, starts every command through `login(1)` and `exec -l`; Noa cannot set a child's `argv[0]`, so only the shells listed get the login flag |
| `initial-command` | as `command` | unset | What only the first pane Noa starts runs; every later pane runs `command`. The CLI `-e` wins over it. Like `-e`, it is not run again when the config is reloaded |
| `working-directory` | `inherit`, `home`, absolute path, `~` or `~/path` | `inherit` | Where a pane starts when nothing more specific applies: a restored session's saved directory, the focused pane's directory (see below), and a scripted spawn's cwd all win. `inherit` is the directory Noa itself was started in. A relative path is refused, since that directory differs between a Finder and a shell launch. A directory that does not exist logs a warning and the pane starts as with `inherit`. The CLI `--working-directory=DIR` sets it for one launch (a relative path there is taken from the current directory) and, like `-e`, opens a fresh window instead of restoring the saved session |
| `window-inherit-working-directory` | `true`, `false` | `true` | A new tab, window, split, floating pane, scratch terminal, or AppleScript/IPC spawn without its own cwd starts in the focused pane's directory (as reported by the shell's OSC 7). `false`: it starts in `working-directory` instead |
| `env` | `KEY=VALUE`, `KEY=`, or empty | none | Repeatable. Sets an environment variable for every new pane's child, after Noa's own `TERM`, `COLORTERM` and `TERM_PROGRAM`, so it can override them. `KEY=` removes a variable an earlier `env` line set (not one Noa inherited); an empty `env =` removes every variable set so far, including by an earlier config file. Names are letters, digits and `_`, not starting with a digit. The value is everything after the first `=`, spaces included. A variable an AppleScript or IPC spawn asks for wins over one set here. `+show-config` prints the resolved list |
| `term` | printable ASCII without spaces, up to 64 characters | `xterm-256color` | `TERM` for every new pane's child. Ghostty's own default, `xterm-ghostty`, needs Ghostty's terminfo entry installed; without it programs such as `vim` and `less` fall back to a dumb terminal, so keep the default unless that entry is present |
| `shell-integration` | `detect`, `none`, `bash`, `zsh`, `fish` | `detect` | Noa's shell integration (OSC 133 prompt marks, OSC 7 cwd) for the default shell and for a `command` shell. `detect` chooses it from the shell's name; `none` starts the shell exactly as configured; `bash` / `zsh` / `fish` use that shell's integration whatever the program is called (a wrapper script, a shell installed under another name). Ghostty's `elvish` and `nushell` are refused: Noa ships no integration for them. With one of those three, an unprefixed single-word `command` is started as that shell (see `command`). A command that runs instead of a shell (`direct:`, `shell:`, a command line, `-e`) gets no integration |

Examples:

```
command = /opt/homebrew/bin/fish
initial-command = tmux new -A -s main
working-directory = ~/code
window-inherit-working-directory = false
env = EDITOR=nvim
env = HOMEBREW_NO_ANALYTICS=1
```

## Fonts

| Key | Accepted values | Default | Description |
|---|---|---|---|
| `font-size` | finite decimal `> 0` | `14` | Font size |
| `font-family` | non-empty family name | unspecified | Priority order for the regular face. When unspecified, uses a platform fallback that prefers macOS's `Menlo` |
| `font-family-bold` | non-empty family name | unspecified | Priority order for the bold-specific family |
| `font-family-italic` | non-empty family name | unspecified | Priority order for the italic-specific family |
| `font-family-bold-italic` | non-empty family name | unspecified | Priority order for the bold-italic-specific family |
| `font-feature` | comma-separated features: a 4-character ASCII tag, `+tag`, `-tag`, `tag=N` or `tag on`/`tag off` | none | e.g. `calt`, `-calt, -liga, -dlig`, `ss01=1`. Repeatable; an empty value clears the list |
| `font-variation` | `<4-char ASCII axis>=<finite decimal>` | none | e.g. `wght=650`. Repeatable; an empty value clears the list |
| `font-variation-bold` | same as above | none | Variable-font axis for bold |
| `font-variation-italic` | same as above | none | Variable-font axis for italic |
| `font-variation-bold-italic` | same as above | none | Variable-font axis for bold italic |
| `font-synthetic-style` | `true`, `false`, `no-bold`, `no-italic` | equivalent to `true` | Whether synthetic bold/italic is allowed |
| `font-thicken` | `true`, `false` | `true` | Stem thickening of glyphs |
| `font-thicken-strength` | integer `0..=255` | `255` | Thickening strength. `0` has no effect |
| `alpha-blending` | `native`, `linear`, `linear-corrected` | `native` | `linear` variants are recognized but show a diagnostic and currently fall back to `native` |

The family, feature, and variation keys can each be written on multiple lines. Example for the regular face:

```conf
font-family = Fira Code
font-family = Menlo
font-feature = calt
font-feature = -dlig
font-variation = wght=550
```

## Theme, colors, cursor

| Key | Accepted values | Default | Description |
|---|---|---|---|
| `theme` | one bundled theme name | unspecified | Name of a `.conf` file under `crates/noa-theme/vendor/themes/` or `crates/noa-theme/themes/` (Noa's own `Noa` theme), minus the extension. `light:NAME,dark:NAME` picks one of two themes by the system appearance |
| `background` | `#RRGGBB`, `RRGGBB`, `#RGB`, `RGB` or an X11 color name (`red`, `DarkSlateGray`) | theme value | Background color override |
| `foreground` | `#RRGGBB`, `RRGGBB`, `#RGB`, `RGB` or an X11 color name (`red`, `DarkSlateGray`) | theme value | Foreground color override |
| `cursor-color` | `#RRGGBB`, `RRGGBB`, `#RGB`, `RGB` or an X11 color name (`red`, `DarkSlateGray`), `cell-foreground` or `cell-background` | the text color of the cell under the cursor | Cursor fill. `cell-foreground` / `cell-background` take the colors of the cell under the cursor (swapped on an SGR 7 inverse cell). A program's OSC 12 color wins over it |
| `cursor-text` | as for `cursor-color` | the background color of the cell under the cursor | Color of the glyph under a block cursor |
| `cursor-opacity` | finite decimal | `1.0` | Clamped to `0.0..=1.0`. Fades a focused pane's cursor fill and its block-cursor glyph color toward the cell's own colors; an unfocused pane's cursor stays opaque |
| `adjust-cursor-thickness` | integer pixels (`2`, `-1`) or a percentage (`50%`, `-25%`) | unchanged | Grows or shrinks the line width of the bar, underline and hollow-block cursors. A pixel value is added; a percentage scales. Never thinner than 1 pixel |
| `adjust-cursor-height` | as for `adjust-cursor-thickness` | unchanged | Grows or shrinks the height of the block, bar and hollow-block cursors, centered vertically in the cell and never taller than the cell or shorter than 1 pixel |
| `cursor-style-unfocused` | `block_hollow`, `block`, `bar`, `underline`, `none` | `block_hollow` | noa-specific key: the cursor a pane draws while it does not own the keyboard (an inactive split, an unfocused window, an open search prompt). `none` hides it |
| `cursor-color-unfocused` | as for `cursor-color` | `cursor-color` | noa-specific key: the cursor fill of a pane that does not own the keyboard |
| `cursor-animation` | `none`, `smooth` | `none` | noa-specific key: with `smooth`, a focused pane's cursor glides from its old cell to its new one over 100ms instead of jumping. Each frame of the glide is a redraw |
| `selection-foreground` | `#RRGGBB`, `RRGGBB`, `#RGB`, `RGB` or an X11 color name (`red`, `DarkSlateGray`) | theme value | Selected text color override |
| `selection-background` | `#RRGGBB`, `RRGGBB`, `#RGB`, `RGB` or an X11 color name (`red`, `DarkSlateGray`) | theme value | Selected background color override |
| `palette` | `N=<color>` (`N` is `0`–`255`; a color as for `background`) | theme value | Repeatable. Overrides one entry of the 256-color palette on top of the theme; an empty value clears the entries so far |
| `minimum-contrast` | finite decimal `1.0..=21.0` | `1.0` | Lower bound of the WCAG contrast ratio. `1.0` means no correction |
| `cursor-style` | `block`, `bar`, `underline`, `block_hollow` | blinking block | Default cursor shape; a program can still change it with DECSCUSR (`CSI q`) |
| `cursor-style-blink` | `true`, `false` | equivalent to `true` | Cursor blinking. It also blinks when only the shape is specified |
| `cursor-stop-blinking-after` | non-negative integer (seconds) | `10` | noa-specific key whose **default deviates from Ghostty** (which blinks forever) — see [Deviations from Ghostty defaults](#deviations-from-ghostty-defaults): after this many seconds with no keyboard/IME input or output on the focused pane, the cursor settles solid so an idle noa schedules no blink wake-ups. Any activity resumes blinking. `0` never stops (Ghostty-parity behavior) |
| `ember-idle-after` | integer seconds `0..=86400` | `0` | Opt-in idle companion; `0` disables it. Idle Ember in Settings adjusts it live in 30-second steps. After input and focused-pane output are quiet, Ember fades in at the pane's bottom-right, plays for 4.8 seconds, then rests with an analytic question emote. Every 20 seconds it blinks, bobs, looks around, or re-asks (2.4 seconds each); gestures stop after 10 minutes of resting. Input or output fades it out over 0.30 seconds; output ends the episode. Main windows only, at least 20 columns × 8 rows; hidden during overlays or IME composition. macOS Reduce Motion uses a still pose and opacity-only dismissal, without gestures. Hot reload resets the episode |
| `background-opacity` | finite decimal | `1.0` | Clamped to `0.0..=1.0`. **Ignored while `glassmorphism` is on any level** (that key installs the level's own opacity — see below) |
| `background-blur-radius` | `true`, `false`, non-negative integer | `0` | macOS blur. `true` maps to `20`, `false` to `0`; integers are clamped to `0..=64`. **Ignored while `glassmorphism` is on any level** (that key installs `64`, the maximum, at every on-level) |
| `glassmorphism` | `off`, `1`, `2`, `3`, `4`, `5` (`true`/`false` are accepted for compatibility, as are `on`/`off`/`yes`/`no`/`0`/`1`, case-insensitively — `true`/`on`/`yes`/`1` all mean level `1`) | `off` | noa-specific key. Renders noa's own chrome (session sidebar, session overview, titlebar tab bar) as translucent frosted panes with a brightened rim instead of opaque ones, matching the native overlays. A 5-step level, not a plain toggle — higher numbers mean *more* transparent. Per level, `background-opacity` / chrome alphas (backdrop/surface/pill): `1` → `0.50` / 0.18·0.16·0.34; `2` → `0.35` / 0.12·0.10·0.26; `3` → `0.20` / 0.07·0.06·0.18; `4` → `0.12` / 0.040·0.034·0.125; `5` → `0.06` / 0.020·0.014·0.085. `background-blur-radius` is `64` (the maximum) at every on-level. As the faces thin out the rim takes over drawing each pane's edge, reaching the foreground color outright at `5` — which is why the ladder stops there. `4` and `5` are panes you read *through* rather than *on*: the text is never faded, but almost nothing else is left. `off` installs the byte-identical opaque chrome palette, so it costs nothing when unused. Any on-level **takes over `background-opacity` and `background-blur-radius`**: frosted chrome over an opaque window has nothing behind it to show through, so those two keys are resolved from the level instead of being honored — configured values are ignored, and a warning names them. Turn `glassmorphism` off to control them yourself. A window created opaque can't become translucent in place, so turning it on in a running opaque session takes full effect on the next launch |

In a terminal, `noa +list-themes` opens an interactive preview like Ghostty's: the theme list on the left, the selected theme's palette and sample text on the right. `F1` lists its keys, `/` searches, `f` cycles all/dark/light themes, `c` copies the theme name (OSC 52), and `Enter` shows how to apply the theme; there `w` writes `theme = <name>` to `~/.config/noa/auto/theme`, which `config-file = ?auto/theme` in your config picks up. `noa +list-themes --plain`, or piping the output, prints the plain list (one theme per line, annotated light/dark).

## Background image

| Key | Accepted values | Default | Description |
|---|---|---|---|
| `background-image` | `noa`, a PNG file path, or a directory path | none | `noa` selects the bundled wallpaper; paths expand `~`. For a directory, the PNG files directly inside it are rotated in name order |
| `background-image-opacity` | finite decimal | `1.0` | Clamped to `0.0..=1.0`. Independent of window opacity |
| `background-image-position` | `top-left`, `top-center`, `top-right`, `center-left`, `center`, `center-right`, `bottom-left`, `bottom-center`, `bottom-right` | `center` | Placement or crop anchor |
| `background-image-fit` | `none`, `contain`, `cover`, `stretch` | `contain` | Scaling method |
| `background-image-repeat` | `true`, `false` | `false` | Tile the image |
| `background-image-interval` | positive integer seconds | `30` | Interval for switching within a directory. Values `1..=4` are rounded up to `5` seconds |

An unspecified or empty `background-image` shows no background image. Only an exact match of `noa`
uses the bundled wallpaper. Only PNG image decoding is supported. If the file is missing, is not a PNG,
or fails to decode, a diagnostic is shown and the background image is disabled.

## Terminal, clipboard, bell

| Key | Accepted values | Default | Description |
|---|---|---|---|
| `scrollback-limit-bytes` | integer `>= 0`, `unlimited` | `50000000` | Total byte count for scrollback. `0` disables it. The pre-1.4 name `scrollback-limit` is still accepted |
| `scrollback-limit-lines` | integer `>= 0`, `unlimited` | `unlimited` | Most scrollback lines kept, not counting the screen; a soft-wrapped line counts once per row. With `scrollback-limit-bytes`, the first limit reached evicts. Eviction drops whole pages, so up to about a quarter more lines may be kept. `0` disables scrollback |
| `image-storage-limit` | integer bytes `>= 0` | `320000000` | Total bytes of decoded Kitty graphics image data kept per terminal. Past the limit the oldest images are evicted first. Same default as Ghostty (320 MB) |
| `abnormal-command-exit-runtime` | integer milliseconds `>= 0` | `250` | A process that exits with a nonzero code within this time of starting is treated as failed to launch: its pane stays open with an error instead of closing. On macOS the error is a red bar along the pane's bottom edge; elsewhere it is printed in the terminal. Any key closes the pane. Takes effect for the next exit. **Deviates from Ghostty on macOS**, which ignores the exit code there because its `login` wrapper hides it; Noa gets the real code, so a quick clean exit (`noa -e /bin/echo hi`) still closes |
| `clipboard-read` | `deny` / `false`, `ask`, `allow` / `true` | `ask` | Policy for programs reading the clipboard (OSC 52, OSC 5522) |
| `clipboard-write` | `deny` / `false`, `ask`, `allow` / `true` | `allow` | Policy for programs writing the clipboard (OSC 52, OSC 5522) |
| `clipboard-write-limit-bytes` | integer `>= 0`, `unlimited` | `67108864` (64 MiB) | Largest OSC 5522 clipboard write; over it the write fails with `EFBIG`. `0` rejects every non-empty write |
| `mouse-shift-capture` | `false`, `true`, `always`, `never` | `false` | Send Shift-modified mouse input to programs that enable mouse reporting. `false` reserves Shift for terminal selection by default; `true` sends it by default. Programs can override either using XTSHIFTESCAPE. `always` and `never` force the policy |
| `mouse-scroll-multiplier` | a number, or `precision:N` and/or `discrete:N` comma-separated; each clamped to `0.01..=10000` | `precision:1,discrete:3` | Rows scrolled per unit of wheel input: `precision` for trackpads (pixel deltas), `discrete` for mouse wheels (one notch = one line). A bare number sets both; a prefixed value sets only that one and keeps the other. Applies to scrollback scrolling, mouse-wheel reports and alternate-scroll arrow keys alike. |
| `scrollbar` | `system`, `never` | `system` | `system` shows a thin scrollbar along a pane's right edge while the pane is scrolled back or the pointer is over that edge; dragging its thumb scrolls the pane, and a press on the track jumps there. `never` shows none (the wheel and scroll keybinds still scroll) |
| `copy-on-select` | `none`, `primary`, `clipboard`, `both` | `primary` on Linux, `none` elsewhere | Copy a finished mouse selection. `primary` is the selection clipboard (none on macOS), `clipboard` the system clipboard, `both` each. The pre-1.4 `true` means `primary` on Linux and `clipboard` elsewhere; `false` means `none` |
| `selection-word-chars` | up to 256 characters, no control characters | unset: `'` `"` `` ` `` `│` `\|` `:` `,` `(` `)` `[` `]` `{` `}` `<` `>` | The characters that end a word when you double-click to select it (and that Quick Look's word lookup stops at). The value replaces the built-in set rather than adding to it, so list every boundary you want: to also stop at `/` and `=`, set the default characters above followed by `/=`. Whitespace and empty cells always end a word. Applies to open panes on reload |
| `right-click-action` | `context-menu`, `paste`, `copy`, `copy-or-paste`, `ignore` | `context-menu` | What a right click does when the program isn't using the mouse. `context-menu` selects the word under the click (or the link, with Cmd/Ctrl held) unless the click is inside the selection, copies it per `copy-on-select`, and opens the menu. `copy` copies the selection to the clipboard and clears it; `copy-or-paste` does that or pastes when nothing is selected |
| `middle-click-action` | `primary-paste`, `clipboard-paste`, `ignore` | `primary-paste` | What a middle click does when the program isn't using the mouse. `primary-paste` pastes the selection clipboard (nothing on macOS, which has none); `clipboard-paste` pastes the system clipboard |
| `clipboard-paste-protection` | `true`, `false` | `true` | Confirmation for pastes that could trigger command execution |
| `file-link-editor` | `default`, `code`, `cursor`, `zed`, `subl` | `default` | Editor CLI for Cmd-clicked local paths with line/column navigation. Must be in Noa's inherited PATH. Directories and launch failures use the default macOS handler. See [Agent workflows](AGENT_WORKFLOW.md) |
| `scrollback-compression` | `true`, `false` | `true` | Compress scrollback pages while the terminal is idle (about 10–30% of their memory for text). History kept is unchanged; a page decompresses when it is next read |
| `title-report` | `true`, `false` | `false` | Allow window title responses via `CSI 21 t` |
| `link-osc8` | `true`, `false` | `true` | Treat OSC 8 hyperlinks as links (Cmd/Ctrl hover underline, click to open, right-click selection). `false` leaves them as plain text; URL matching on the text still applies |
| `cursor-click-to-move` | `true`, `false` | `true` | When the shell asks for click events at its prompt (OSC 133 `click_events=1` or `2`), a plain left click at or below the prompt is sent to the shell as an SGR mouse press so it can move its cursor there. The `cl=` arrow-key form is not supported |
| `vt-window-resize-allowed` | `true`, `false` | `false` | Let a program resize the window with `CSI 8 ; rows ; cols t`. A zero or omitted dimension keeps that dimension; sizes below 40 columns × 10 rows are raised to that. Ignored for split panes, windows with more than one tab, fullscreen windows, the quick terminal and the scratch terminal. On macOS the window is clamped to the screen's visible area and keeps its top-left corner; elsewhere its inner size is only capped at the monitor size. Off by default because any program, including one on a remote host, could change your window size |
| `vt-xt-checksum-report` | `true`, `false` | `false` | Answer DECRQCRA (`CSI Pi ; Pg ; Pt ; Pl ; Pb ; Pr * y`), which reports a checksum of an area of the screen; terminal test suites use it. Off by default because a program can ask one cell at a time and so read back the whole screen, including other programs' output. While off, XTCHECKSUM (`CSI Ps # y`) is ignored too. Noa does not record whether a cell was ever written, so a plain space with no attributes counts as never written |
| `vt-xt-checksum-extension` | comma list of `negate`, `attributes`, `trim`, `undrawn`, `full`, each optionally `no-`-prefixed; or `true` / `false` for all | `negate,attributes,trim,no-undrawn,no-full` | How the DECRQCRA checksum is calculated after a reset (xterm's `checksumExtension`); a program can change it with XTCHECKSUM until the next reset. Listed flags apply over the default. `negate`: report the negated sum (DEC). `attributes`: add bold, underline, blink, inverse and invisible to each cell. `trim`: omit plain spaces other than the first cell. `undrawn`: count never-written cells as spaces instead of skipping them. `full`: use the full codepoint instead of the DEC 8-bit value. esctest's `--xterm-checksum` expects `no-negate,no-attributes,no-trim,full` |
| `visual-bell` | `true`, `false` | `false` | Flash the window on BEL |
| `audible-bell` | `true`, `false` | `false` | Play a platform sound on BEL |
| `audible-bell-when-unfocused` | `true`, `false` | `false` | Only sound the audible bell when unfocused |
| `audible-bell-dock-bounce` | `true`, `false` | `false` | Trigger Dock attention on an unfocused audible BEL. macOS only |
| `auto-approve` | `true`, `false` | `false` | Initial value for agent CLI auto approval in new tabs |
| `auto-approve-trust` | `true`, `false` | `true` | Answer the folder trust screen Claude Code, codex and agy open on start in a folder not yet trusted (choosing to trust it) in every tab, whether or not its auto approval is on. Hot reloads |
| `send-selection-send-enter` | `true`, `false` | `false` | Send Enter after the send-selection picker pastes into the target pane |
| `ember` | `true`, `false` | `false` | Show Ember, the pane list in the macOS menu bar, at launch. View → Ember in Menu Bar toggles it for the session. macOS only |
| `permission-panel` | `true`, `false` | `false` | While an agent waits for an approval, float a panel over every app, on every Space, with one card per waiting pane: its name, cwd and the dialog read from its screen, 許可する (answers the dialog with its first choice, Claude Code's Bash dialog and commands auto approval withholds included) and ペインへ移動. The panel never takes keyboard focus. Closing it hides it until another approval is asked for, or until Show Approval Panel (`approval-panel.show`) shows it again. Hot reloads. macOS only |

## Server and remote client

Noa's server is disabled by default. Client Mode connects another Noa instance to a server pane through the command palette's single **Attach Remote** entry; there is no connection-settings form in the GUI. With an SSH hub configured the entry [lists its devices](#remote-control-through-an-ssh-hub) first.

| Key | Accepted values | Default | Description |
|---|---|---|---|
| `server-enable` | `true`, `false` | `false` | Start the JSON-RPC/WebSocket server. No listening socket is opened while disabled |
| `server-port` | integer `1..=65535` | `61771` | Control and raw attach WebSocket port |
| `server-bind` | IP address | `127.0.0.1` | Listening interface. A non-loopback value opts into LAN exposure |
| `server-token` | non-empty string | generated token file | Bearer token override. When set, automatic token-file generation and loading are skipped |
| `server-scopes` | comma-separated subset of `read`, `control`, `input`, `attach` | `read` | Scopes the server may grant. Interactive raw attach is disabled unless `attach` is listed explicitly |
| `client-remote` | `host:port` | unspecified | Target noa-server endpoint. If omitted, **Attach Remote** prompts for an endpoint for that attempt |
| `client-token` | non-empty string | unspecified | Bearer token for Client Mode. Takes precedence over `client-token-file`; `+show-config` always displays it as `<redacted>` |
| `client-token-file` | file path | unspecified | File containing the Client Mode bearer token. Used only when `client-token` is unset; surrounding whitespace is trimmed |

A minimal loopback setup is:

```conf
# Server Mac
server-enable = true
server-scopes = read,control,attach

# Client Mac
client-remote = 127.0.0.1:61771
client-token-file = ~/.config/noa/remote-server-token
```

Copy the server's token into the client token file through a secure channel; do not commit tokens to source control. `client-token` is convenient for temporary local setups, but stores the secret in plaintext configuration.

Noa's WebSocket transport does not provide TLS. Before the first connection to a non-loopback `client-remote`, the UI asks you to confirm that the endpoint is on a trusted LAN or behind a protected tunnel. Cancelling the warning opens no socket. When using a tunnel, the network between endpoints is assumed to be protected by the tunnel. A loopback tunnel endpoint cannot be distinguished from a purely local connection, so the warning does not fire in that case.

Client Mode persistence stores only the endpoint, remote pane ID, cached title and, for a device's pane, the ID of the server instance that the pane belongs to. Tokens, one-time attach URLs, retry state, and remote input are never persisted. Restored remote tabs remain detached until an explicit retry; they are not respawned as local shells.

See [noa-server-protocol.md](api/noa-server-protocol.md) for scope and attach-channel details.

### Remote control through an SSH hub

With `remote-host = true`, `remote-hub` and `remote-name` all set, Noa keeps an `ssh` connection to the hub open and lets approved devices operate it, whether or not `server-enable` is set. All three hot reload. It needs `/usr/sbin/sshd` (part of macOS; `openssh-server` on Linux), a hub whose host key is in `~/.ssh/known_hosts`, and this device's key registered on the hub. The key and the approved devices are in `<data dir>/noa/remote/`, sockets and session files in `/tmp/noa-remote-<uid>/`. While a device is connected, the machine does not go to sleep on its own; the display does. The design is [remote-control.md](specs/remote-control.md).

With `remote-hub` and `remote-name` set, **Attach Remote** lists the devices of the hub, also when `remote-host = false`. A device is operated only after you compared its fingerprint and approved it as a host, and after it approved this one as a viewer. `client-remote`, when set, stays as an entry below the devices. The `ssh` connection starts with the first use, and a device's own connection ends 60 seconds after its last pane is closed. Restored panes of a device stay detached until **Attach Remote** retries them, and then reconnect without a limit.

`Noa +remote` registers this device on the hub and decides which devices are trusted; `Noa +remote --help` lists its commands. `join` prints the `remote-hub` and `remote-name` lines to add here and changes no config file.

#### Setting it up

1. On the hub, with Rust and a C compiler, build `noa-hub`, the program that relays, in a checkout of Noa. It ends up in `target/release`.

   ```bash
   cargo build --release --locked -p noa-remote --bin noa-hub
   ```

2. Install it where an SSH command finds it; otherwise write its path in the `ssh` commands below and give it to `join` with `--noa-hub`. Add an ordinary user `noa` without a password, and put into its `~/.ssh/authorized_keys` only the public key that each of your Macs logs in with, a separate one for each Mac: whoever holds one of them can list, register and revoke devices. Both `.ssh` and `authorized_keys` must belong to `noa`, with write permission for nobody else; otherwise `noa-hub` refuses them and `join` fails. In the configuration of `sshd`, set `MaxSessions` to 64 for this user and reload it: each connected device takes a session, and OpenSSH allows 10 per connection by default.

3. On each Mac, log in once to accept the hub's host key, and register the Mac under a name of its own. `join` runs `noa-hub enroll` on the hub through your SSH login.

   ```bash
   ssh noa@hub.example noa-hub devices
   Noa +remote join noa@hub.example --name home-mini
   ```

   Add the lines it prints to the config, and `remote-host = true` on a Mac that others may operate.

4. Approve in both directions, each time only when the fingerprint equals the one that `Noa +remote devices` shows on the other Mac.

   - On the Mac that operates, here `office-mbp`, choose `home-mini` in **Attach Remote** and approve it as a host. This returns to the list. Choose `home-mini` again: only now does the request go there. Leave the card open.
   - `home-mini` shows a notification. Approve the viewer there in **Remote Devices…** or in a terminal:

     ```bash
     Noa +remote approve viewer office-mbp
     ```

   - `office-mbp` asks again by itself and connects, within about a minute.

5. Open windows: **Attach Remote** → the device → **Open All Windows**, one window or a single pane.

6. When a device is lost, here `office-mbp`, delete the key it logged in with from `~/.ssh/authorized_keys` of `noa` and of every other account that accepts it, then remove the device from the hub:

   ```bash
   ssh noa@hub.example noa-hub revoke office-mbp
   ```

   On each of your other Macs, `Noa +remote devices` shows whether it is an approved viewer, an approved host or both. Revoke it in the roles it is listed in, which also ends its open connection. On a Mac that it operated:

   ```bash
   Noa +remote revoke viewer office-mbp
   ```

   On a Mac that operated it:

   ```bash
   Noa +remote revoke host office-mbp
   ```

| Key | Accepted values | Default | Description |
|---|---|---|---|
| `remote-hub` | `[user@]host[:port]`, an IPv6 address in brackets, port `1..=65535` | unspecified | SSH destination of the hub that relays between your devices, e.g. `noa@hub.example:443` or `noa@[2001:db8::1]:22`. It is passed to `ssh`, so a value that starts with `-`, or has whitespace, control characters or shell metacharacters, is refused with a diagnostic and the key stays unset |
| `remote-name` | 1–32 of `a-z`, `0-9` and `-`, first and last a letter or digit | unspecified | This device's name on the hub, e.g. `home-mini`: the one its key is registered under. With another name Noa does not go online and says which name the hub has. Any other value is refused with a diagnostic and the key stays unset |
| `remote-host` | `true`, `false` | `false` | Whether other approved devices may operate this Noa. A device that is not approved yet is announced by a desktop notification and gets no access |

## Quick Terminal and sidebar

| Key | Accepted values | Default | Description |
|---|---|---|---|
| `quick-terminal-hotkey` | global hotkey chord, or `none` / `off` / `false` | `cmd+grave` | System-wide hotkey for the Quick Terminal. An empty value also disables it |
| `quick-terminal-size` | positive finite decimal, or percentage | `0.4` | Ratio relative to screen height. Clamped to `0.1..=1.0`. e.g. `40%` |
| `quick-terminal-autohide` | `true`, `false` | `true` | Automatically hide when focus is lost |
| `quick-terminal-screen` | `main`, `mouse`, `macos-menu-bar` | `mouse` | Which display the quick terminal appears on, resolved fresh on every show. **Default deviates from Ghostty (`main`)** — see [Deviations from Ghostty defaults](#deviations-from-ghostty-defaults) |
| `quick-terminal-position` | `top`, `bottom`, `left`, `right`, `center` | `top` | Screen edge the quick terminal slides in from. `center` neither slides nor fades: it appears and disappears in place |
| `quick-terminal-animation-duration` | finite decimal seconds `>= 0` | `0.2` | How long the quick terminal takes to slide in or out. `0` shows and hides it instantly |
| `tab-bar-position` | `top`, `sidebar` | `top` | Where a window lists its tabs. noa-specific key. `sidebar` lists them in the sidebar, one row per tab in tab order, in place of the session cards, and opens new windows with the sidebar shown; while the sidebar is hidden the top bar comes back. On macOS `top` keeps the native AppKit tabs, and `sidebar` keeps a window's tabs inside one window with no native tab bar (the top bar shown while the sidebar is hidden is drawn by noa). A reload moves the tabs of open windows; on macOS it applies to windows opened afterwards and leaves open windows as they are, since AppKit's tab bar cannot be taken off a window once it has one |
| `sidebar-enabled` | `true`, `false` | `false` | Initial sidebar visibility for new windows |
| `sidebar-width` | finite decimal `200..=600` | `360` | Sidebar width (points) |
| `sidebar-tab-height` | finite decimal `20..=80` | `30` | Height of one tab row (points); applies when `tab-bar-position = sidebar` |
| `sidebar-font-size` | finite decimal `8..=20` | `11.5` | Session sidebar font size (points) |
| `sidebar-hotkey` | in-app keybind chord, or `none` / `off` / `false` | unspecified | Rebinds the sidebar toggle's in-app chord (default `cmd+shift+s`). **Not** a system-wide hotkey — it only fires while noa is focused. `none` / an empty value keeps the default chord. A chord already used by another binding (e.g. `cmd+t`) is rejected with a diagnostic |
| `sidebar-preview-lines` | integer `0..=20` | `5` | Number of trailing lines shown in a card. `0` means no preview |

See [KEYBINDINGS.md](KEYBINDINGS.md#global-system-hotkeys) for the syntax of global hotkey chords and
the corresponding keys.

## Scratch Terminal

A disposable popup terminal, centered on the focused window and spawned in the focused pane's cwd (falling back to noa's own process cwd when none is reported). Distinct from the Quick Terminal above: no animation, no persistence across toggles, single instance, and no global hotkey. It closes on: re-pressing the toggle chord, the popup losing focus, the shell exiting, `cmd+w` inside the popup, a config reload, or app quit, always tearing down the pty immediately, with no confirmation.

| Key | Accepted values | Default | Description |
|---|---|---|---|
| `scratch-terminal-key` | in-app keybind chord, or `none` / `off` / `false` | `cmd+shift+t` | Toggles the scratch terminal popup. **Not** a system-wide hotkey — it only fires while noa is focused. `none` / an empty value disables the command outright (the chord then falls through to the pty). A chord already used by another binding is rejected with a diagnostic |
| `scratch-terminal-size` | `<cols>x<rows>` in terminal cells | `100x25` | The popup's grid size, e.g. `120x40`. Clamped to at most 90% of the focused window's inner size on each axis |

## macOS

| Key | Accepted values | Default | Description |
|---|---|---|---|
| `macos-option-as-alt` | `false` / `none`, `true` / `both`, `left` / `only-left`, `right` / `only-right` | `false` | Scope in which the Option key is treated as terminal Alt |
| `macos-titlebar-style` | `native` / `tabs`, `transparent` | `native` | Titlebar style for regular terminal windows |
| `macos-non-native-fullscreen` | `true`, `false` | `false` | Use borderless fullscreen instead of a native fullscreen Space |
| `macos-titlebar-proxy-icon` | `visible` / `true`, `hidden` / `false` | `visible` | Whether to show the focused pane's OSC 7 pwd as a proxy icon in the titlebar |
| `macos-applescript` | `true`, `false` | `true` | Install the AppleScript / Apple Event bridge at launch. When `false` the handlers are never registered, so scripting the app does nothing |

On non-macOS platforms, macOS-specific display and window behaviors are no-ops.

## Keybindings

`keybind` is repeatable, and entries are applied to the default bindings in order from top to bottom.

| Key | Accepted values | Default | Description |
|---|---|---|---|
| `keybind` | `<chord>=<action>`, `<chord>=unbind`, `clear`, empty | Noa's default bindings | Repeatable. Adds or overrides a chord, unbinds one, or clears every binding so far; an empty value restores the default bindings. See [KEYBINDINGS.md](KEYBINDINGS.md) |

```conf
keybind = cmd+i=tab.set-title
keybind = cmd+t=unbind
keybind = clear
keybind = cmd+shift+n=tab.new
```

- `keybind = <chord>=<action>`: adds or overrides a chord
- `keybind = <chord>=unbind`: unbinds a chord
- `keybind = clear`: removes all default and added bindings up to that point

See [KEYBINDINGS.md](KEYBINDINGS.md) for chord syntax, the full list of canonical actions, and the default bindings.

### `spawn:` (Noa extension)

`spawn:<command line>` starts a program in the background. Ghostty has no such action. It is
accepted by `keybind` and `command-palette-entry`, but not by AppleScript's `perform action`, and
it has no menu item or default palette entry.

- The text after `spawn:`, with surrounding whitespace trimmed, runs as `$SHELL -l -c <text>`
  (`/bin/sh` when `SHELL` is unset or empty). A login shell reads the login startup files
  (for zsh `.zshenv`, `.zprofile` and `.zlogin`, for bash `.bash_profile`), not the interactive ones such
  as `.zshrc`, so a Noa started from the Dock finds on `PATH` only what those files add. When
  in doubt, give the program's full path.
- It runs in the focused pane's working directory when that is a directory that exists,
  otherwise in your home directory.
- It is detached: stdin, stdout and stderr go to `/dev/null`, it gets its own process group,
  and it keeps running after Noa quits. Noa logs the start and any failure to start, and shows
  nothing else.
- `spawn:` with nothing after it is not a valid action.

```conf
keybind = cmd+alt+d=spawn:open -a Calculator
```

## Command palette

`command-palette-entry` is repeatable, and entries are applied to the default palette entries in order from top to bottom.

| Key | Accepted values | Default | Description |
|---|---|---|---|
| `command-palette-entry` | `title:<text>,description:<text>,action:<action>`, `clear`, empty | Noa's default entries | Repeatable. Adds an entry after the ones so far, `clear` removes every entry so far (the defaults too), and an empty value restores the defaults. `title` and `action` are required; a value in double quotes is read as a Zig string literal, so it can hold commas and escapes such as `\n` or `\xNN`. The action takes the same names as `keybind`; an action Noa has no command for (for example Ghostty's `text:` or `csi:`) logs a warning and the entry is left out |

```conf
command-palette-entry = clear
command-palette-entry = title:Split Right,action:new_split:right
command-palette-entry = title:"Focus Left",description:"Focus the split to the left, if any.",action:goto_split:left
```

A `spawn:` action (see [`spawn:`](#spawn-noa-extension)) whose command line contains a comma
must be in double quotes, since the entry's fields are split on commas outside quotes. Inside
the quotes, write `"` as `\"` and `\` as `\\`.

```conf
command-palette-entry = title:"Agent Dashboard",action:"spawn:~/bin/agent-dashboard --ports=8080,8081"
```

Unknown keys and invalid values show a diagnostic, and that override is not applied.

## Importing a Ghostty config

`noa --import-ghostty-config` reads Ghostty's candidate config and copies the lines that Noa recognizes
as importable into `$XDG_CONFIG_HOME/noa/config`. If the target file already exists, it is not overwritten.
Unsupported lines are not removed; they are commented out with `# `.

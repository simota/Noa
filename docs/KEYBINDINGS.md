# Noa Keyboard Shortcut Reference

The keyboard shortcuts Noa handles (excluding
shell-side keys). The default bindings are implemented at
`KeybindEngine::default()` in `crates/noa-app/src/commands/keybind.rs`.
Config `keybind =` entries are applied on top of this default table in
order. The list of active bindings can also be checked from the CLI:

```bash
noa +list-keybinds
```

Agent workflow additions: **⌘⇧J** opens the next unread notification
(`session.next-notification`). **Compose Prompt** (`agent.compose-prompt`) and
**Read Output Snapshot** (`terminal.read-output`) are available from the command
palette and can be assigned custom keys. **⌘⌥-click** previews local text files;
**⌘-click** opens them in the configured editor. See [Agent workflows](AGENT_WORKFLOW.md).

## Config `keybind =`

`keybind = <chord>=<action>` adds to or overrides the default table.
The same chord takes the later entry. `keybind = <chord>=unbind` clears
that chord, and `keybind = clear` clears all bindings defined before it.

```text
keybind = cmd+i=prompt_surface_title
keybind = cmd+t=unbind
keybind = cmd+shift+n=tab.new
```

`<chord>` is `+`-separated. Modifier aliases are `cmd`/`command`/`super`/`meta`,
`ctrl`/`control`, `alt`/`option`, `shift`. Keys accept a single character,
`plus`, arrow keys such as `arrowup`/`arrow_up`/`up` (short aliases allowed),
`pageup`/`page_up`, `pagedown`/`page_down`, `home`, `end`, `enter`/`return`, and
`grave`/`backtick` (`` ` ``).

`<action>` uses a name from the "canonical action list" below.
`noa +list-keybinds` only shows currently active bindings, so actions
that are unbound by default aren't printed. Some Ghostty-style action
names, such as `new_tab`, `prompt_surface_title`,
`toggle_quick_terminal`, `jump_to_prompt:-1` / `jump_to_prompt:1`,
`scroll_to_top` / `scroll_to_bottom`, are also accepted as compatible input.
To make ⌘↑ / ⌘↓ scroll to the top / bottom as in Ghostty 1.3, set
`keybind = cmd+arrow_up=scroll_to_top` and `keybind = cmd+arrow_down=scroll_to_bottom`.

### Canonical Action List

| Category | Action |
|---|---|
| App | `about`, `preferences`, `preferences.edit-config-file` (Ghostty's `open_config` / `open_config:os_open` also works), `preferences.edit-config-file-in-new-window` (Ghostty's `open_config:new_window` also works; off macOS, edits the config with `$VISUAL`, else `$EDITOR`, else `vi` in a new window; on macOS it opens the file like `preferences.edit-config-file`, as Ghostty's macOS app does), `config.reload`, `app.quit`, `spawn:<command line>` (Noa extension; starts the command in the background through a login shell, see [CONFIGURATION.md](CONFIGURATION.md#spawn-noa-extension)) |
| Edit | `copy`, `paste`, `pane.send-selection`, `copy-mode`, `copy-mode.left`, `copy-mode.right`, `copy-mode.up`, `copy-mode.down`, `copy-mode.line` |
| Terminal | `terminal.clear`, `terminal.clear-scrollback`, `terminal.select-all`, `terminal.export-scrollback`, `terminal.pipe-scrollback-to-pager` |
| Font | `font-size.increase`, `font-size.decrease`, `font-size.reset` |
| Search | `search.find`, `search.next`, `search.previous`, `search.clear` |
| Scroll | `scroll.line-up`, `scroll.line-down`, `scroll.page-up`, `scroll.page-down`, `scroll.top`, `scroll.bottom`, `scroll.prev-prompt`, `scroll.next-prompt` |
| Tab | `tab.new`, `tab.close`, `tab.next`, `tab.previous`, `tab.set-title`, `tab.move-to-new-window` (Ghostty's `move_tab_to_new_window` also works), `tab.move-left`, `tab.move-right`, `tab.move:N` (Ghostty's `move_tab:N` also works; moves N places; macOS stops at the ends, elsewhere it wraps around), `tab.select-1` … `tab.select-9` |
| Window | `window.new`, `window.close`, `fullscreen.toggle` |
| Split | `split.new-left`, `split.new-right`, `split.new-up`, `split.new-down`, `split.focus-left`, `split.focus-right`, `split.focus-up`, `split.focus-down`, `split.resize-left`, `split.resize-right`, `split.resize-up`, `split.resize-down`, `split.equalize`, `split.toggle-zoom` |
| Floating pane | `float.new`, `float.toggle-focus`, `float.focus-next`, `float.focus-previous`, `float.toggle-collapse`, `float.toggle-maximize`, `float.cycle-anchor` (only `float.new` and `float.toggle-focus` have default chords: `cmd+shift+y` / `cmd+shift+i` on macOS, `ctrl+shift+y` / `ctrl+shift+i` elsewhere) |
| UI | `session-overview.toggle`, `command-palette.toggle`, `quick-terminal.toggle`, `secure-keyboard-entry.toggle`, `background-opacity.toggle` (macOS; Ghostty's `toggle_background_opacity` also works; holds every window opaque until toggled again, and does nothing when `background-opacity` is 1 or the focused window is fullscreen), `sidebar.toggle`, `auto-approve.toggle`, `ember.toggle`, `agent-dashboard.open`, `remote-devices.open`, `theme-settings.open` |
| Agent workflows | `session.next-notification`, `session.rename` (opens the inline rename on the current session's sidebar card, showing the sidebar if it is hidden; in a window whose sidebar lists its tabs (`tab-bar-position = sidebar`), opens the Set Tab Title prompt), `approval-panel.show` (macOS; shows the `permission-panel` again after it was closed), `agent.compose-prompt`, `terminal.read-output` |

`tab-overview.toggle` is also accepted as a compatible name for
`session-overview.toggle`. If the input contains `_`, the name with `-`
substituted is also matched. The full Ghostty-style alias table is
sourced from `ghostty_action_alias` in
`crates/noa-app/src/commands/keybind.rs`.

For copy mode, Ghostty-style aliases `copy_mode` and
`copy_mode:left|right|up|down|line` are accepted. `copy_mode` enters with only a
cursor; the directional actions enter and immediately extend the selection.
`copy_mode:line` enters with the cursor's line selected, and in copy mode acts
as the Select line key below. It has no default binding outside copy mode.

## Global (While Terminal Is Focused)

### App / Window / Tab

| Key | Action |
|---|---|
| ⌘Q | Quit |
| ⌘T | New tab |
| ⌘N | New window |
| ⌘W | Close tab |
| ⌘⇧W | Close window |
| ⌘⌃F | Toggle fullscreen |
| ⌘1 – ⌘9 | Select tab 1-9 |
| ⌘⇧] | Next tab |
| ⌘⇧[ | Previous tab |

### Splits

| Key | Action |
|---|---|
| ⌘D | Add pane to the right |
| ⌘⇧D | Add pane below |
| ⌘⌃← / → / ↑ / ↓ | Move split focus |
| ⌘⌥← / → / ↑ / ↓ | Move split focus (alias) |
| ⌘⌃⇧← / → / ↑ / ↓ | Resize split |
| ⌘⌃= | Equalize splits |
| ⌘⇧Enter | Toggle split zoom |

Add Pane Left / Add Pane Up have no default keybinding. They can be run
from the command palette or the right-click context menu. Panes can be
added up to 3 per row/column, up to 9 panes per tab maximum. Adding a
pane past the limit is a no-op. In the command palette and right-click
context menu, Add Pane directions that can no longer be created are
disabled. Split actions have no menu bar entry. They are reachable via
keybindings, the command palette, and the right-click context menu (Add
Pane Left / Add Pane Right / Add Pane Up / Add Pane Down / Equalize Splits
/ Toggle Split Zoom).

### Edit / Terminal / Font

| Key | Action |
|---|---|
| ⌘C | Copy |
| ⌘V | Paste |
| ⌘⇧M | Send selection to pane |
| ⌘A | Select all |
| ⌘K | Clear screen |
| ⌘= / ⌘⇧+ | Increase font size |
| ⌘- | Decrease font size |
| ⌘0 | Reset font size |

### Search

| Key | Action |
|---|---|
| ⌘F | Open search prompt |
| ⌘G | Find next |
| ⌘⇧G | Find previous |

⌘⇧F is intentionally left unassigned for future use.

### Copy Mode

| Key | Action |
|---|---|
| ⇧← / ⇧→ / ⇧↑ / ⇧↓ | Enter copy mode and select one cell in that direction |

The direct gestures are disabled on the alternate screen and pass through to
the running TUI. The cursor-only `copy-mode` action has no default binding.

Within copy mode these keys move the cursor and clear a selection; with ⇧ they
extend it:

| macOS | Linux | Moves to |
|---|---|---|
| ← / → / ↑ / ↓ | the same | The next cell or row |
| ⌥← / ⌥→ | Ctrl+← / Ctrl+→ | The start / end of the word, then of the previous / next one |
| Home / End, ⌘← / ⌘→ | Home / End | The start / end of the row |
| PageUp / PageDown | the same | One page up / down |
| ⌘Home / ⌘End | Ctrl+Home / Ctrl+End | The oldest row / the end of the output |

| macOS | Linux | Action |
|---|---|---|
| ⌘L | Alt+L | Select the whole line, soft-wrapped rows included; again, one more line in the direction of the selection |
| Enter | Enter | Copy the selection and exit |
| Escape | Escape | Clear the selection; without one, exit |

Words end where a double-click's do ([`selection-word-chars`](CONFIGURATION.md)),
but go on across a soft wrap. In copy mode, Home, End, PageUp and PageDown with ⇧
extend the selection instead of scrolling. If you bind one of the keys above,
other than the plain and ⇧ arrows, Enter and Escape, to a command that does not
scroll, that command keeps the key.

An unbound pty key, such as any typed character, exits and passes through. All
exits return the viewport to the live bottom.

### Scroll (Viewport Manipulation, Not Sent to pty)

| Key | Action |
|---|---|
| ⇧PageUp / ⇧PageDown | Scroll 1 page |
| ⇧Home / ⇧End | Jump to top / bottom |
| ⌘↑ / ⌘↓, ⌘⇧↑ / ⌘⇧↓ | Jump to previous / next prompt (requires shell integration OSC 133) |

The one-line scroll actions remain configurable but have no default binding.

### Overlay Launchers

| Key | Action |
|---|---|
| ⌘⇧O | Toggle Session Overview (tab overview) |
| ⌘⇧P | Toggle command palette |
| ⌘⇧S | Toggle sidebar |

Actions with no default keybinding can also be run from the command
palette / menu. They include Reload Configuration, Clear
Scrollback, Toggle Quick Terminal, Secure Keyboard Entry, About, Open
Preferences, Open Theme & Settings, Export Scrollback, Pipe Scrollback
to Pager, Toggle Auto Approve, Set Tab Title, Move Tab to New Window,
Remote Devices….

> Unbound ⌘-combination keys are swallowed and never leak to the pty.

## Windows of Another Device

While a window mirrored from a remote device has the focus, the same keys act
on the machine the command belongs to:

| Runs on | Actions |
|---|---|
| That device | New Tab, New Window, Close Tab (⌘W; the last pane open there stays open and only its window here closes), Add Pane, Resize Split, Equalize Splits, Move Tab, Move Tab to New Window, Set Tab Title, Rename Session, Toggle Auto Approve, new float and float collapse / maximize / anchor |
| This machine | everything that only looks or moves here: copy, search, scrolling, copy mode, font size, zoom, focus, tab selection, palette, settings, Clear Scrollback (of the copy kept here), Quick Terminal, Scratch Terminal (opens in this machine's home), Close Window and Quit (the panes there stay open) |
| The pane there, from here | Paste, Compose Prompt |
| Not available here | widget programs, `spawn:` commands, Clear, Discard Restored History, Checkpoint Scrollback |

A change that the device refuses, or that is made while it is away, changes
nothing and says so.

## Global System Hotkeys

System-wide hotkeys via Carbon `RegisterEventHotKey`. These fire even
when the app isn't focused. Configurable via config.

| Config key | Default | Action |
|---|---|---|
| `quick-terminal-hotkey` | `cmd+grave` (⌘`) | Toggle Quick Terminal |

`sidebar-hotkey` is **not** a global hotkey: it rebinds the sidebar
toggle's in-app chord (default ⌘⇧S, `sidebar.toggle`) and only fires
while noa is focused. `none` / an empty value keeps the default chord;
a chord already used by another binding is rejected with a diagnostic.
The Sidebar menu item's shortcut follows the effective chord.

The syntax is a `+`-separated chord (e.g. `cmd+shift+t`). Modifier
aliases: `cmd`/`command`/`super`/`meta`, `ctrl`/`control`, `alt`/`option`,
`shift`. Keys accept letters, digits, and the following tokens.

- Symbols: `=`/`equal`, `-`/`minus`, `[`/`leftbracket`, `]`/`rightbracket`,
  `;`/`semicolon`, `,`/`comma`, `.`/`period`, `/`/`slash`
- Basic keys: `enter`/`return`, `tab`, `space`, `escape`/`esc`
- Backtick: `grave`, `backtick`, `` ` ``
- Backslash: `backslash` or `\`. Registers both ANSI `\` and the JIS Yen (`¥`) / Ro key
  simultaneously
- JIS-specific: `yen`/`jis-yen`/`intl-yen` (`¥`),
  `underscore`/`jis-underscore`/`intl-ro` (`_`). The `jis_`/`intl_`
  spellings with `_` in place of `-` also work

Unlike in-app `keybind`, global hotkeys don't accept arrow keys,
`PageUp` / `PageDown`, or `Home` / `End`. A hotkey can be disabled with
`none` / `off` / `false` / an empty value.

## Key Handling Within Overlays

Each overlay is modal: while it's shown, key input never reaches the
pty.

### Search Prompt (⌘F)

| Key | Behavior |
|---|---|
| Escape | Close and clear the query |
| Enter / ⇧Enter | Move to next / previous match while staying open |
| ⌘G / ⌘⇧G | Next / previous while staying open |
| ⌘F (press again) | Close (keeps highlight and active match) |
| Backspace | Delete 1 character |
| Printable characters | Append to query |

### Command Palette (⌘⇧P)

| Key | Behavior |
|---|---|
| Escape | Close without executing |
| Enter | Run the selected command |
| ↑ / ↓ | Move selection |
| ⌘⇧P | Close (toggle) |
| Printable characters | Append to query (subsequence filtering) |

### Remote Devices

| Key | Behavior |
|---|---|
| ↑ / ↓ | Move selection |
| Enter | On a device: ask whether to approve or revoke it. In the question: take the selected answer (Not now at first) |
| ⌘C | Copy the fingerprint of the selected line; the other lines of a device copy the key that it uses or asks with |
| Escape | Back from the question to the list, then close |

### Session Overview (⌘⇧O)

| Key | Behavior |
|---|---|
| ← / → / ↑ / ↓ | Move tile selection |
| Enter | Open the selected tab |
| Escape | Two stages: clears the search query if one exists, otherwise closes |
| Tab | Toggle quick-look zoom |
| ⌘1 – ⌘9 | Switch directly to a tab |
| Printable characters | Append to search query |

### Confirmation Dialogs (Paste Protection / OSC 52 / Close Confirmation)

| Key | Behavior |
|---|---|
| Enter / y | Confirm / execute |
| Escape / n | Cancel |

### Sidebar Inline Rename

| Key | Behavior |
|---|---|
| Enter | Confirm (empty string is treated as cancel) |
| Escape | Cancel |

## Mouse + Modifiers

| Action | Behavior |
|---|---|
| ⇧ + click / drag / wheel | Bypasses mouse tracking mode for local selection / scroll |
| ⌘ + hover | Pointer + underline over a link (OSC 8 / auto-detected URL) |
| ⌘ + left click | Open the hovered link |
| Left double-click | Select word |
| Left triple-click | Select line |
| Right click | Focus the pane and show the split context menu |

## Primary Sources

- `crates/noa-app/src/commands/keybind.rs`: `KeybindEngine`, default bindings, config application (source of truth)
- `crates/noa-app/src/commands/command.rs`: `AppCommand`, action name conversion
- `crates/noa-app/src/commands/key_token.rs`: chord parser, key aliases
- `crates/noa-app/src/commands.rs`: facade / re-export of the above modules
- `crates/noa-app/src/macos_menu.rs`: menu accelerators + context menu
- `crates/noa-app/src/app/event_loop.rs`: key / mouse routing
- `crates/noa-app/src/app/input_ops.rs`: search prompt / command palette / confirmation dialogs
- `crates/noa-app/src/macos_hotkey.rs`: global hotkeys
- `docs/CONFIGURATION.md`: complete reference of config keys, values, and defaults

# Web Preview widget: implementation plan

| | |
|---|---|
| slug | web-preview |
| status | plan; deleted by unit `wp-join` once the code says it |
| as-of | 2026-12-22, checked against `f343844e` |
| crate | `widgets/web-preview` (binaries `web-preview`, bundled as `Noa Web Preview`, and `web-preview-control`) |
| ships | macOS only |

Contents: [1 Architecture](#1-architecture) · [2 Modules and signatures](#2-modules-and-signatures) · [3 Units](#3-units) · [4 AC coverage](#4-ac-coverage) · [5 Open questions](#5-open-questions)

## 0. Findings that shape the design

### 0.1 Two premises of the request do not hold in the code

1. **There is no dynamic image path in noa-gpui 0.4.0.** `Renderer::create_image` is reachable only through `Setup` (`noa-gpui-platform-0.4.0/src/app.rs`), which `App::new` lends to the build closure once. `ImageStore` (`noa-gpui-render-wgpu-0.4.0/src/images.rs`) has `new`, `create` and `get`: nothing updates or frees a texture. The existing widgets work around it: `widgets/widget-host/src/main.rs` `upload` uploads every packaged image during setup, `widgets/verify/src/native_preview.rs` starts a separate process per enlarged image, and `widgets/verify/src/thumbnail.rs` `sample` paints at most 96×64 quads. None of them can show a live page. Decision: a `CALayer` above the widget's Metal layer (1.6).
2. **No widget looks for a draft in the target pane.** The guards in use are `SendTextOptions { refuse_shell, require_paste_mode }` (`crates/noa-ipc/src/client.rs`; used by `widgets/verify/src/live/ipc.rs` `IpcNoa::type_text`) and the agent's reported state (`Pane::reports_ready` in `widgets/verify/src/live/runner.rs`). `has_input` in `widgets/ember/src/agent/mod.rs` finds an input line but does not read what is in it. Nor can one be built from these alone: `handle_send_text` (`crates/noa-ipc/src/server.rs`) takes no condition on what was typed since the screen was read. Nor does an empty screen prove an empty line: input is accepted (`PtyInputQueue`) before the agent draws it. Decision: use the same guards, check that the input line is empty, and let Noa refuse the send when its own record of the input does not say the same, or when the pane got any input after that check (1.10).

### 0.2 Measured on this machine

Throwaway probes against Google Chrome 159.0.8154.113 and noa-gpui 0.4.0 on macOS, 2026-12-22. `wp-join` turns the Chrome rows into the end-to-end test.

| Question | Result | Consequence |
|---|---|---|
| Does `--remote-debugging-pipe` work (fd 3 in, fd 4 out, NUL-terminated JSON)? | Yes, with `--headless=new` | No TCP port is opened |
| Are Chrome's helper processes in its process group? | Yes, all of them | `killpg` reaches every process |
| What if both pipe ends close (owner killed)? | Chrome exits by itself, 0.35–3.3 s, no survivor | Second line of defence after the guard |
| What if only its input closes and its output is not read? | Still running after 10 s | The guard process must send SIGKILL |
| Does Chrome start inside an agent's sandbox? | No: `Failed to create a ProcessSingleton` (its socket directory is outside the allowed paths) | The end-to-end test runs unsandboxed, like the noa-pty tests |
| Size of a screencast frame at 390×844, device scale 2 | 390×844 pixels; `Page.captureScreenshot` gives 780×1688 | Live view is 1×, the frozen frame is sharp |
| Frames when acknowledgements are held back | 3 frames for a 60-step animation; a late acknowledgement brings no newer frame, so the final state is never shown | Acknowledge to Chrome at once and drop stale frames ourselves |
| Frames when acknowledged at once | 60 for 60 steps | |
| Page without a viewport meta tag on a 390-wide mobile viewport | `pageScaleFactor` 0.325, `deviceWidth` 390; clicks, `DOM.getNodeForLocation` and `DOM.getBoxModel` all use CSS px (1200 wide) | `css = fraction × deviceWidth ÷ pageScaleFactor` |
| `metadata.deviceWidth` against the configured width | Can differ (756 against 768, a scrollbar) | Map with each frame's own metadata, never the configured viewport |
| `Fetch.enable` with `file://*` | Pauses documents, iframes, images and link clicks; `failRequest` stops them | Enforces the worktree limit |
| HTTP redirect to `file://` | Chrome refuses: `net::ERR_UNSAFE_REDIRECT` | |
| A popup opens | The original page sends no frames until the popup is closed | Close every popup |
| Browser-level `Target.setAutoAttach` | Also attaches service workers of built-in extensions, paused | Disable extensions; release every target that is not a page |
| `Page.setWebLifecycleState frozen` | Timers, `requestAnimationFrame` and CSS animations stop; DOM queries, evaluation and screenshots still work; `active` resumes timers | Freezes the page while annotating; evaluation still changes the DOM, so the host refuses it meanwhile (1.8). `Animation.setPlaybackRate` is not used: after 0 → 1 the CSS animation did not resume |
| A renderer is killed | `Target.targetCrashed` arrives | Distinguishes a page crash from a browser exit |
| `CALayer` added to the winit view's layer | The view is flipped (`isGeometryFlipped` is true), so a frame in logical points from the top left matches noa-gpui; the only sibling is wgpu's `RawWindowMetalLayer`; replacing a 640×400 image took 1.3 ms in a debug build | Confirms 1.6. The pixels on screen were not captured: a person confirms them |
| Lock file with the objc2 crates of 2.1 | No package that `widgets/verify/Cargo.lock` lacks. With default features, `objc2-app-kit` asks for `objc2-core-video`, which it lacks | `default-features = false` is required |

### 0.3 Rejected alternatives

| Alternative | Why not |
|---|---|
| Widget owns Chrome, the CLI connects to the widget | The CLI must also work without the widget, so an owner outside the widget is needed anyway, and ownership would have to move between processes |
| `--remote-debugging-port` | Other local users and web pages can reach a loopback port |
| `noa_gpui_core::widgets::WebView` | The request rules out an embedded WebView |
| Painting quads as Verify does | A readable page needs hundreds of thousands of quads per frame |
| `create_image` per frame | Never freed: about 4 MB per 1280×800 frame |
| Patching noa-gpui to update textures | Outside the agreed dependency change. When noa-gpui can update an image, `ui/surface.rs` is the only file to change |
| Holding the CDP acknowledgement until the widget has drawn | Loses the final frame (0.2) |

## 1. Architecture

### 1.1 Processes and ownership

```text
Noa ── helper_program::open ──► web-preview (widget)          web-preview-control open/click/… (CLI)
                                     │ attach                         │ one request
                                     └──────────┬─────────────────────┘
                                 Unix socket, 0600 in a 0700 directory
                                                ▼
                              web-preview-control serve   ← the session host, one per worktree
                                  │ CDP over fds 3/4            │ lifetime pipe (stdin)
                                  │                             ▼
                                  │                web-preview-control guard
                                  ▼                             │ parent of, and killpg on
                              Chrome (own process group, own profile) ◄┘
```

- **The session host owns Chrome.** The widget and the CLI are both clients, so there is one code path and no handover. Whichever comes first starts it.
- The host is the binary `web-preview-control` beside the widget's own executable (`Contents/Helpers` in the bundle, `target/<profile>` in a checkout).
- The client spawns the host with its own process group and null stdin, stdout and **stderr**. Noa reads a helper's stderr to its end before it reaps it (`read_tail` in `crates/noa-app/src/helper_program.rs`), so an inherited stderr would keep Noa waiting for the host.
- One session per worktree. The key is the canonical path of the nearest ancestor holding `.git`, else the canonical directory itself.

### 1.2 Session lifetime

The session ends, and with it the host, the guard, Chrome and the profile, when any of these is true:

1. `close` is requested.
2. No widget is attached and 15 minutes (`CLI_LEASE`) have passed since the last CLI request. A session no CLI request has touched within that time ends as soon as its last widget detaches.
3. The host gets SIGINT, SIGTERM or SIGHUP.
4. The host dies in any way: the guard ends the rest.

Stop sequence: `Browser.close`; after 3 s close the pipes; the guard then sends SIGKILL to the process group, waits until `killpg(pgid, 0)` reports `ESRCH`, deletes the profile and exits.

| Killed with SIGKILL | What cleans up |
|---|---|
| Host | The guard sees EOF on its stdin, waits 3 s, kills the group, deletes the profile |
| Guard | The host sees EOF on the guard's report pipe, closes the CDP pipes (Chrome exits by itself) and kills the group if it is still there after 5 s |
| Host and guard together | Both pipe ends are closed, so Chrome exits by itself (0.2). The next host start deletes any profile whose lock is free |

`serve` takes an exclusive `flock` on the socket's path with the extension `lock` before it binds, as `Server::start_at` in `widgets/workflow/src/service.rs` does. The loser of a race exits 0 and both clients connect to the winner.

### 1.3 Chrome launch

Search order: `serve --browser=PATH`, `NOA_WEB_PREVIEW_BROWSER`, `browser` in `<state>/settings.json`, then Google Chrome, Chromium, Microsoft Edge, Brave Browser in `/Applications` and `~/Applications` (on Linux, the usual executable names on `PATH`). An override must be an absolute path to an executable regular file. A bad override is an error, never a silent fallback.

Flags: `--headless=new --remote-debugging-pipe --user-data-dir=<profile> --no-first-run --no-default-browser-check --disable-breakpad --disable-extensions --disable-component-extensions-with-background-pages --disable-background-networking --disable-sync --hide-scrollbars --mute-audio --use-mock-keychain --password-store=basic about:blank`. Chrome's own sandbox stays on: `--no-sandbox` is never passed.

The environment is cleared and only `HOME`, `PATH`, `TMPDIR`, `LANG`, `LC_ALL` and `USER` are passed on, so API keys and `NOA_*` do not reach the browser.

### 1.4 Wire protocol

A message is `u32` JSON length, `u32` blob length (both big-endian), the JSON, the blob. The blob carries image bytes, so frames are not base64-encoded a second time. Limits: JSON 1 MiB from a client and 4 MiB from the host, blob 32 MiB. An oversized length is refused before anything is allocated.

- Client to host: `ClientMessage::Request { id, protocol_version, request }`, `ClientMessage::FrameTaken { seq }`.
- Host to client: `ServerMessage::Reply { id, result }`, `ServerMessage::Event(Event)`.
- A CLI call is one connection with one request. The widget keeps one connection, sends `Attach` first and then uses it for requests and events.
- Request IDs are per connection; replies may arrive out of order.
- A different `protocol_version` is refused with `invalid_request` and a message that asks for a restart of Noa.
- The host checks the peer's user with `getpeereid` (as `same_user` in `widgets/workflow/src/service.rs`), accepts at most 8 connections, and gives a new connection 2 s for its first message.

`Reply` and `Event` are adjacently tagged (`tag = "kind", content = "data"`), because serde cannot tag a sequence internally.

### 1.5 Frames and backpressure

```text
Chrome ─► host: decode JSON, acknowledge at once ─► Outbox (1 newest frame per widget)
       ─► socket, only when the widget has taken the last one ─► decode thread (1 waiting, 1 decoding)
       ─► newest decoded frame (1) ─► CALayer contents (1)
```

- The host acknowledges every `Page.screencastFrame` immediately and overwrites the waiting frame.
- `Outbox` holds at most one frame and sends it only after `FrameTaken` for the previous one. Session views are coalesced too: only the newest is kept.
- Bound per widget: one encoded frame in the host; one encoded and at most three decoded frames in the widget. `Page.startScreencast` gets `maxWidth`/`maxHeight` 2560, JPEG quality 80.
- The screencast runs only while a widget is attached and the page is not frozen.

### 1.6 Showing the frame

`ui/surface.rs` owns one `CALayer`, added to `NSWindow.contentView.layer` of the widget's window with `zPosition` 1. The page area is a noa-gpui widget that paints only a background and takes the input; the layer takes no events.

- `Screen::woken` hands over the newest decoded frame as a `CGImage`, inside a `CATransaction` with actions disabled.
- After each `Screen::prepare`, the layer's frame is set to the page rectangle in logical points, clipped to `UiTree::visible_rect`.
- **A layer covers everything noa-gpui draws**, menus and dialogs included. The layer is hidden while the page area is hidden, or while the `window_rect` of any of `UiTree::overlays` meets the page rectangle.
- For the same reason annotation marks, the drag rectangle and the hover outline are drawn into the pixels by `feedback::annotate::draw`, which also makes the annotated screenshot. What the person sees is what the agent gets.
- `--demo --snapshot` has no window: there the frame is uploaded with `Headless::create_image` and painted with `PaintCx::image`.
- On Linux the crate builds and its logic is compiled, but the page area says that the preview is available on macOS only.

### 1.7 Coordinates

`P` is the page rectangle in window points: the frame scaled to fit the page area, never enlarged. `M` is the metadata of the frame on display.

```text
css_width  = M.deviceWidth  / M.pageScaleFactor
css_height = M.deviceHeight / M.pageScaleFactor
css_x = (pointer.x - P.x) / P.width  * css_width
css_y = (pointer.y - P.y) / P.height * css_height
```

- The host computes `css_width` and `css_height` once, into `FrameMeta`. The window's backing scale never enters, because noa-gpui events and layer frames are both in logical points.
- A press outside `P` is not sent. A drag that began inside is clamped to `P`.
- Wheel: `Event::Wheel` counts positive `y` as content moving down, CDP counts positive `deltaY` as scrolling down, so the sign is inverted. The delta is scaled by `css_width / P.width`.
- Pointer moves keep only the newest position and wheel deltas are summed until the next frame of the event loop.

Keyboard, while the page area has the focus:

| noa-gpui event | CDP |
|---|---|
| `KeyDown` of a named key other than Space | `Input.dispatchKeyEvent` `rawKeyDown` or `keyDown`, then `keyUp` |
| `KeyDown` of Space or a character | Not sent: `Text` follows for the same press. With Ctrl no `Text` follows, so it is sent like a named key |
| `Text` of one ASCII character, a space included | `keyDown` with `text`, then `keyUp`, so the page sees key events |
| Any other `Text` (a committed IME text, a paste) | `Input.insertText` |
| `Composition` | Not sent. The uncommitted text shows in a line under the page |
| `KeyDown` with Cmd | The widget's own shortcuts; ⌘C, ⌘X, ⌘V, ⌘A and ⌘Z go to the page as `commands` of `Input.dispatchKeyEvent` |
| Escape | To the page; ⇧Escape leaves the page area |

Space is the one named key that `InputState::translate` (`noa-gpui-platform-0.4.0/src/input.rs`) reports as both `KeyDown` and `Text`. `Event` has no key-up variant, so `keyUp` follows at once. The platform turns the IME on only when `Widget::text_input_area` returns a rectangle (`sync_ime` in `noa-gpui-platform-0.4.0/src/app.rs`), so the page area returns one at the last click.

### 1.8 State

The host's `SessionView` is the only source of truth; clients never derive the state themselves. `revision` rises with every change.

| `Phase` | Entered by | Leaves by |
|---|---|---|
| `Starting` | host start, `Restart` | `Ready`, `NoBrowser`, `Crashed` |
| `Ready` | first page target attached | `Crashed`, `Closed` |
| `NoBrowser { searched }` | nothing found, or a bad override | `Restart` |
| `Crashed { reason }` | pipe EOF, guard report, `Target.targetCrashed` | `Restart`, or `Open` |
| `Closed { reason }` | 1.2 | final |

`Load` is `Blank`, `Loading`, `Loaded` or `Failed { reason }`. `Restart` returns to the last URL and viewport.

Console, network and annotations live in the host in bounded rings with a rising `seq`. The widget asks for what follows the last `seq` it has. `frozen` is set from `Freeze` until `Unfreeze`; a crash, `Restart` and the last widget detaching clear it too. Annotations survive `Unfreeze` and reloads, because each belongs to its own stored frame.

While the page is frozen, no client can change it, so an annotation describes the element in the picture:

- The host answers `Attach`, `Status`, `Console`, `Network`, `Inspect`, `Screenshot` of the viewport, `Restart`, `Close`, `Unfreeze` and the `Feedback…` requests. Every other request, `Evaluate` and a full-page `Screenshot` included, is refused with `conflict` before anything goes to Chrome.
- A mark names its picture. `FeedbackAdd` carries the `FrozenFrame::id` of the picture that was on display when the person pressed, taken from its `FrameMeta::frozen` and not from the newest `SessionView`. When the page is not frozen, or frozen as another picture, the host answers `conflict` before it looks up an element or stores anything, so a late mark cannot land on a picture frozen since by another widget. IDs start at the host's start time in milliseconds and rise from there, so neither `Restart` nor a new host uses one again.
- The refusal begins when `Freeze` arrives. `Freeze` itself goes on once Chrome has answered every request of the refused kinds that was sent before it, a timed-out evaluation included. After 10 s without that answer it fails with `conflict` and the page stays live.

### 1.9 Debugging data

- Console: `Runtime.consoleAPICalled`, `Runtime.exceptionThrown`, `Log.entryAdded`. The source is the top stack frame, one-based.
- Network: `requestWillBeSent`, `responseReceived`, `loadingFinished`, `loadingFailed` joined by request ID; a redirect closes one entry and opens the next. The `ExtraInfo` events, which carry the raw cookies, are not consumed. Bodies are never fetched.
- Iframes in another process are attached as child sessions, so their console and network entries are listed too.
- Inspection: `DOM.getNodeForLocation` or `DOM.querySelector`, then `DOM.getBoxModel`, `CSS.getComputedStyleForNode` reduced to `STYLE_PROPERTIES`, and `DOM.getOuterHTML`. The selector is the shortest of: a unique `#id`, a unique `[data-testid]`, a path of `tag:nth-of-type` from the nearest unique ancestor. It is checked with `querySelectorAll`.

### 1.10 Feedback and sending

1. **注釈モード** sends `Freeze`: the host waits for earlier changes to the page (1.8), stops the screencast, sets the lifecycle state to `frozen`, takes a PNG at the viewport's scale and stores it. Hit tests therefore run against the DOM that the picture shows.
2. A click picks an element, a drag of more than 4 points a region, each on the picture shown at the press (1.8). Each gets a comment and can be edited or deleted.
3. `FeedbackPrompt` makes the prompt and one annotated PNG per frozen frame. The person reads and edits it in a text area.
4. **送信** or **コピー**. Nothing is sent without this press.

Send steps, in order; the first refusal ends it with its reason and leaves the prompt as it is:

1. Connect with scopes `read, control, input`, as `IpcConnect::connect` in `widgets/verify/src/live/ipc.rs` does, including its minimum version for `refuse_shell`. The server must also list `inputSeqV1` (`Client::has_capability`): an older Noa ignores the condition of step 6 and would paste over a draft.
2. The server instance (`Client::server_instance_id`) is the one the pane was chosen from.
3. The pane exists, has not exited, and holds `claude`, `codex` or `agy`.
4. The agent reports `input` without `blocked`, or `finished` (the rule of `Pane::reports_ready`).
5. The input line is empty, by two checks. `Client::input_seq` gives the pane's input number, or `NotReady` while the line is not settled (below). 300 ms later the tail of the screen is read with `noa.getGrid`, whose spans keep their attributes (`Attr::Faint` in `crates/noa-ipc/src/protocol.rs`). `noa_ipc::Client` has no method for it, so it goes over a second read-only connection with tungstenite, as `server_version` in `widgets/verify/src/live/ipc.rs` does. Text after the prompt sign that is entirely faint is a placeholder and counts as empty. Any other text is a draft. An input line that is not found is refused too. The pause proves nothing: a key accepted before the number was read leaves the line not settled, however late the agent draws it, and a later one raises the number.
6. Paste through `Client::send_text_at` with that number, `require_paste_mode` and `refuse_shell`; wait 150 ms; send `\r` with the number the paste returned and `refuse_shell` (`send_steps` and `SUBMIT_DELAY` in `widgets/repo-browser/src/live.rs` give the order and the pause). Input before the paste stops the paste, input after it stops the Enter.

If step 6 fails after the paste, or Noa answers the paste with `OutcomeUnknown`, the message says that the text may be in the input line, and nothing is sent again.

The input number belongs to Noa and is new (2.3, wp-feedback). `PtyInputQueue` (`crates/noa-app/src/io_thread/input_queue.rs`) gets a counter of what its `reserve` and `queue` accept: every key, paste, IPC send and attached client of a local pane passes through one of them. Only reports that hold no text are left out: `focus_report_bytes` (`crates/noa-app/src/app/helpers/surface.rs`) and SGR reports of pointer motion and the wheel (`encode_mouse_motion`, `encode_mouse_wheel` in `crates/noa-app/src/mouse.rs`). `noa.sendText` with `expectInputSeq` compares the number and raises it in one step; on a difference it writes nothing and answers `NotReady`, like the other two guards.

The line is **settled** when the agent is neither at work nor asking (its last report, if there is one, is not `running`, `permission` or `blocked`) and the order of the input, not a pause, shows that nothing is left in the line. The agent reads its input in that order, so the last input counted decides. It is one of these:

- None since the pane opened.
- An Enter (`\r` alone) accepted while the agent was neither at work nor asking, with a report of `running` since. That Enter submitted the line, and the turn is over. If the turn had another cause, the agent has still run all of it since, and the screen decides.
- The second of two such Enters in a row. It submits what the first may have left, such as a file name it only completed.

After anything else, a single key or a click included, the line is not settled until one of these holds again. `PtyInputQueue` learns of agent reports from `SessionDelta::AgentStatus`, where `user_event` in `crates/noa-app/src/app/event_loop.rs` receives it. An attached client's input goes through `queue`, and a later key can overtake it, so a pane that has had any is not settled again.

A remote pane has no such queue in this process, so `input_seq` fails there. Wherever a condition cannot be kept, 送信 is refused with the reason and コピー stays.

Prompt text: instructions and comments are the person's words, outside any fence. Page-derived text (URL, title, selector, HTML, styles) is inside a fence labelled as untrusted page data. The fence is longer than the longest run of backticks inside it, so the content cannot close it. Control characters other than newline and tab, bidirectional controls and zero-width characters are removed; every field has a length limit and a visible mark where it was cut.

Over `MAX_PROMPT_BYTES`, HTML is shortened first, then styles. Comments are never shortened. When the rest alone is over the limit, `compose` returns `too_large` with the number of bytes over it, and there is no prompt: 送信 and コピー stay disabled with that reason until the person shortens or deletes annotations, which makes the prompt again. An edit of the prompt that goes over the limit disables 送信 only.

### 1.11 Trust boundaries

| Boundary | Rule |
|---|---|
| Page → host | CDP strings are data: bounded, never used as a path or a command. File names come from counters |
| Page → worktree files | `policy::check` allows `http`, `https` and `file` inside the canonical worktree. `Fetch.enable` on `file://*` applies it to every document and subresource. A main frame that ends anywhere else is sent to `about:blank` with a stated reason |
| Page → person | Popups are closed and listed in the console with their URL. JavaScript dialogs are dismissed and listed. Downloads are denied |
| Page → agent | CLI output puts page-derived values under `"page"`; the skill and the prompt say that it is untrusted |
| Secrets | `redact` replaces the values of `Authorization`, `Proxy-Authorization`, `Cookie`, `Set-Cookie`, and any header whose name contains `token`, `secret`, `api-key`, `apikey`, `password`, `session` or `csrf`, before an entry is stored. URLs lose user info and the values of query parameters with such names. HTML excerpts lose the `value` of password and hidden inputs |
| Other users | Socket 0600 in a 0700 directory, peer user check, state directory 0700, files 0600, no TCP port |
| Same user | Trusted, as in `docs/BOT.md`: `evaluate` runs any script in the page and can read what the page can read |

### 1.12 Failures

| Failure | Shown | Way on |
|---|---|---|
| No browser | ブラウザが見つかりません, with the paths searched | A path field and 再試行 |
| Chrome does not start, or exits | The exit status and the last line of its stderr | 再起動 |
| Page crash | ページがクラッシュしました | 再読み込み |
| Load failure | The `errorText` of `Page.navigate` or `Network.loadingFailed`, with a Japanese explanation for the common ones | 再試行 |
| Refused URL | Which rule refused it | The address field keeps the text |
| Host not reachable | 接続が切れました | Reconnects once by itself, then 再接続 |
| Evaluation or screenshot takes over 10 s | `timeout`; `outcome_unknown` where the page may have changed | |
| Noa server off | Only sending is disabled, with the setting to change; copying works | |
| Noa without `inputSeqV1`, or a remote pane | Only sending is refused, with the reason; copying works | |
| Noa cannot vouch that the input line is empty (not settled, 1.10) | 入力欄が空か確かめられません; nothing was pasted | The person looks at the pane and presses Enter twice on the empty line, then 送信; or コピー |
| The picture changed before a mark was added | 画面が変わりました; the comment typed so far is kept | Pick again on the picture now shown |
| Input reached the pane during a send | Whether the prompt was pasted or not | Before the paste 送信 again; after it the person finishes in the pane |
| Prompt over its limit | How many bytes it is over; 送信 and コピー are disabled | Shorten or delete comments; the prompt is made again |

### 1.13 Files on disk

`<state>` is `dirs::data_dir()/noa/web-preview`, 0700. `<state>/settings.json` holds the browser override. `<state>/<key>/profile-<pid>/` is deleted when the session ends. `<state>/<key>/shots/` keeps the newest 100 PNGs, because prompts already sent point to them.

`NOA_WEB_PREVIEW_STATE_DIR` and `NOA_WEB_PREVIEW_RUNTIME_DIR` replace `<state>` and the socket's base directory `/tmp`, for tests. Socket paths are at most 103 bytes, the limit `socket_path` in `widgets/workflow/src/service.rs` keeps for macOS.

## 2. Modules and signatures

### 2.1 Manifest

As `widgets/workflow/Cargo.toml`: its own `[workspace]`, `default-run = "web-preview"`, a default feature `native` that turns on the GUI crates, and the first `[[bin]]` named `web-preview` (the checker's `read_cargo` takes the first one) with `required-features = ["native"]`. The library is `web_preview`.

| Dependency | Version | Notes |
|---|---|---|
| `noa-gpui-platform` (`native`), `-core`, `-scene`, `-text` | 0.4.0 | optional, `native` |
| `noa-ipc`, `noa-config` | path | |
| `serde` (derive), `serde_json`, `sha2`, `libc`, `dirs`, `base64`, `png`, `zune-jpeg` (no default features, `std`), `tungstenite` | 1, 1, 0.10, 0.2, 6, 0.23, 0.18, 0.5, 0.24 | |
| `objc2` | 0.6 | macOS, optional, `native`, like all below |
| `objc2-foundation` | 0.3 | `default-features = false`; `std`, `NSArray`, `NSGeometry`, `NSObject`, `NSString`, `NSThread` |
| `objc2-core-foundation` | 0.3 | `default-features = false`; `std`, `objc2`, `CFBase`, `CFData`, `CFCGTypes` |
| `objc2-core-graphics` | 0.3 | `default-features = false`; `std`, `objc2`, `CGImage`, `CGColorSpace`, `CGDataProvider` |
| `objc2-quartz-core` | 0.3 | `default-features = false`; `std`, `CALayer`, `CATransaction`, `objc2-core-foundation` |
| `objc2-app-kit` | 0.3 | `default-features = false`; `std`, `NSApplication`, `NSResponder`, `NSView`, `NSWindow`, `NSGraphics`, `objc2-core-foundation`, `objc2-quartz-core` |
| `tempfile` (dev) | 3 | |

`Cargo.lock` starts as a copy of `widgets/verify/Cargo.lock`, so the versions stay the locked ones. The `[profile.dev.package.*]` entries of the other widgets are kept.

### 2.2 Module list

"Owner" is the unit that writes the body. `wp-foundation` creates every file; a file with another owner starts as a stub that has the signatures below and returns `Error::new(ErrorCode::Unavailable, …)` or an empty value.

| Module | File | Owner |
|---|---|---|
| library root, binaries | `src/lib.rs`, `src/main.rs`, `src/bin/web-preview-control.rs` | wp-foundation |
| `error`, `limits`, `model`, `wire`, `outbox`, `paths`, `policy`, `redact`, `link` | `src/<name>.rs` | wp-foundation |
| `testkit` (`#[cfg(test)]`) | `src/testkit.rs` | wp-foundation |
| `browser` (traits) | `src/browser/mod.rs` | wp-foundation |
| `browser::{find, guard, pipe, chrome}` | `src/browser/<name>.rs` | wp-browser |
| `session` (trait, config) | `src/session/mod.rs` | wp-foundation |
| `session::{host, page, devtools, inspect}` | `src/session/<name>.rs` | wp-session |
| `service`, `client`, `cli` | `src/<name>.rs` | wp-control |
| `frame` | `src/frame.rs` | wp-preview |
| `feedback` (declares submodules) | `src/feedback/mod.rs` | wp-foundation |
| `feedback::{prompt, annotate, send}` | `src/feedback/<name>.rs` | wp-feedback |
| `ui`, `ui::panel` (widget binary) | `src/ui/mod.rs`, `src/ui/panel.rs` | wp-foundation |
| `ui::{toolbar, preview, geometry, surface}` | `src/ui/<name>.rs` | wp-preview |
| `ui::{debug, feedback}` | `src/ui/<name>.rs` | wp-feedback |

`main.rs` includes `widgets/shared/appearance.rs`, `keys.rs` and `chrome/*` with `#[path]`, as `widgets/workflow/src/main.rs` does, so the `ui` modules belong to the widget binary and everything else to the library.

### 2.3 Signatures that cross units

`error.rs`, `limits.rs`:

```rust
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ErrorCode {
    InvalidRequest, NavigationRefused, Conflict, NotFound, Unavailable, Storage,
    NoBrowser, BrowserCrashed, LoadFailed, EvaluationFailed, Timeout, OutcomeUnknown, TooLarge,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Error { pub code: ErrorCode, pub message: String }
impl Error {
    pub fn new(code: ErrorCode, message: impl Into<String>) -> Self;
    pub fn exit_code(&self) -> u8;
}
pub type Result<T> = std::result::Result<T, Error>;

pub const PROTOCOL_VERSION: u32 = 1;
pub const MAX_CONSOLE: usize = 500;
pub const MAX_NETWORK: usize = 500;
pub const MAX_ANNOTATIONS: usize = 20;
pub const MAX_COMMENT_CHARS: usize = 2_000;
pub const MAX_TEXT_CHARS: usize = 4_096;
pub const MAX_URL_CHARS: usize = 2_048;
pub const MAX_HTML_CHARS: usize = 4_000;
pub const MAX_PROMPT_BYTES: usize = 120 * 1024;
pub const MAX_EVALUATION_BYTES: usize = 64 * 1024;
pub const MAX_CLIENT_JSON: usize = 1024 * 1024;
pub const MAX_HOST_JSON: usize = 4 * 1024 * 1024;
pub const MAX_BLOB: usize = 32 * 1024 * 1024;
pub const MAX_FRAME_SIDE: u32 = 2_560;
pub const MAX_IMAGE_SIDE: u32 = 8_192;
pub const MAX_SHOTS: usize = 100;
pub const CLI_LEASE: Duration = Duration::from_secs(15 * 60);
pub const STOP_GRACE: Duration = Duration::from_secs(3);
```

`MAX_PROMPT_BYTES` stays below `noa_ipc::MAX_SEND_TEXT_BYTES` (250 KiB, measured after JSON encoding). The longest comments alone, 20 of 2,000 characters of 4 bytes, are 160,000 bytes and exceed it; 1.10 says what happens then.

`model.rs` (all types derive `Clone, Debug, PartialEq, Serialize, Deserialize`):

```rust
pub struct Viewport { pub width: u32, pub height: u32, pub scale: f32, pub mobile: bool }
impl Viewport {
    pub const MOBILE: Viewport;   // 390 × 844, scale 2, mobile
    pub const TABLET: Viewport;   // 820 × 1180, scale 2, mobile
    pub const DESKTOP: Viewport;  // 1280 × 800, scale 2
    pub fn custom(width: u32, height: u32) -> Result<Viewport>;  // 200..=3840 × 200..=2160
    pub fn parse(text: &str) -> Result<Viewport>;                // "mobile", "tablet", "desktop", "WxH"
}
pub enum Phase { Starting, Ready, NoBrowser { searched: Vec<String> }, Crashed { reason: String }, Closed { reason: String } }
pub enum Load { Blank, Loading, Loaded, Failed { reason: String } }
pub struct CssRect { pub x: f64, pub y: f64, pub width: f64, pub height: f64 }

pub enum Level { Debug, Info, Warning, Error }
pub enum ConsoleSource { Console, Exception, Browser, Preview }
pub struct ConsoleEntry {
    pub seq: u64, pub level: Level, pub source: ConsoleSource, pub text: String,
    pub url: Option<String>, pub line: Option<u32>, pub column: Option<u32>, pub at_ms: u64,
}
pub struct Header { pub name: String, pub value: String }
pub struct NetworkEntry {
    pub seq: u64, pub method: String, pub url: String, pub kind: String, pub status: Option<u16>,
    pub mime: Option<String>, pub started_ms: u64, pub duration_ms: Option<f64>, pub size: Option<u64>,
    pub failure: Option<String>, pub request_headers: Vec<Header>, pub response_headers: Vec<Header>,
}
pub struct ConsoleFilter { pub after: Option<u64>, pub min_level: Option<Level>, pub text: Option<String>, pub limit: Option<usize> }
pub struct NetworkFilter { pub after: Option<u64>, pub failed_only: bool, pub text: Option<String>, pub limit: Option<usize> }
impl ConsoleFilter { pub fn matches(&self, entry: &ConsoleEntry) -> bool; }
impl NetworkFilter { pub fn matches(&self, entry: &NetworkEntry) -> bool; }

pub enum Target { Selector(String), Point { x: f64, y: f64 } }
pub struct ElementInfo {
    pub selector: String, pub tag: String, pub text: String, pub html: String,
    pub rect: CssRect, pub styles: Vec<(String, String)>,
}
pub const STYLE_PROPERTIES: &[&str];

pub struct FrozenFrame {
    pub id: u64, pub url: String, pub title: String, pub viewport: Viewport,
    pub css_width: f64, pub css_height: f64, pub path: PathBuf,
}
pub enum Mark { Element(Box<ElementInfo>), Region(CssRect) }
impl Mark { pub fn rect(&self) -> CssRect; }
pub struct Annotation { pub id: u64, pub frame: u64, pub mark: Mark, pub comment: String }
pub struct Feedback { pub revision: u64, pub frames: Vec<FrozenFrame>, pub annotations: Vec<Annotation> }
pub struct PromptDraft { pub text: String, pub screenshots: Vec<PathBuf>, pub shortened: bool }

pub struct SessionView {
    pub revision: u64, pub worktree: PathBuf, pub phase: Phase, pub browser: Option<String>,
    pub url: String, pub title: String, pub load: Load, pub can_go_back: bool, pub can_go_forward: bool,
    pub viewport: Viewport, pub frozen: Option<FrozenFrame>,
    pub console_seq: u64, pub network_seq: u64, pub feedback_revision: u64,
}
pub enum ImageFormat { Jpeg, Png }
pub struct FrameMeta {
    pub seq: u64, pub format: ImageFormat, pub css_width: f64, pub css_height: f64, pub frozen: Option<u64>,
}
```

`wire.rs`:

```rust
pub enum HistoryStep { Back, Forward, Reload, Stop }
pub enum Button { Left, Middle, Right }
pub struct Mods { pub shift: bool, pub ctrl: bool, pub alt: bool, pub meta: bool }
pub enum InputEvent {
    Move { x: f64, y: f64, held: Option<Button>, mods: Mods },
    Press { x: f64, y: f64, button: Button, count: u32, mods: Mods },
    Release { x: f64, y: f64, button: Button, count: u32, mods: Mods },
    Wheel { x: f64, y: f64, dx: f64, dy: f64, mods: Mods },
    Key { key: String, code: String, key_code: u32, text: Option<String>, command: Option<String>, mods: Mods },
    Insert { text: String },
}
pub enum Request {
    Attach, Status, Open { url: String, viewport: Option<Viewport> }, History { step: HistoryStep },
    SetViewport { viewport: Viewport }, Restart { browser: Option<PathBuf> }, Close,
    Input { event: InputEvent }, Click { target: Target, button: Button, count: u32 },
    Type { text: String, target: Option<Target>, submit: bool },
    Console { filter: ConsoleFilter }, Network { filter: NetworkFilter },
    Inspect { target: Target }, Evaluate { expression: String }, Screenshot { full_page: bool },
    Freeze, Unfreeze, FeedbackList,
    FeedbackAdd { frame: u64, mark: MarkRequest, comment: String },  // frame: FrameMeta::frozen of the picture marked
    FeedbackEdit { id: u64, comment: String }, FeedbackDelete { id: u64 }, FeedbackClear, FeedbackPrompt,
}
pub enum MarkRequest { Element(Target), Region(CssRect) }
pub struct Shot { pub path: PathBuf, pub width: u32, pub height: u32 }
pub enum Reply {
    Done, Session(Box<SessionView>), Console(Vec<ConsoleEntry>), Network(Vec<NetworkEntry>),
    Element(Box<ElementInfo>), Value(serde_json::Value), Shot(Shot), Feedback(Feedback),
    Annotation(Box<Annotation>), Prompt(PromptDraft),
}
pub enum Event { Session(Box<SessionView>), Frame(FrameMeta), Ended { reason: String } }
pub enum ClientMessage { Request { id: u64, protocol_version: u32, request: Request }, FrameTaken { seq: u64 } }
pub enum ServerMessage { Reply { id: u64, result: std::result::Result<Reply, Error> }, Event(Event) }

pub fn write_message<T: Serialize>(out: &mut impl Write, message: &T, blob: &[u8]) -> io::Result<()>;
pub fn read_message<T: DeserializeOwned>(input: &mut impl Read, max_json: usize) -> io::Result<Option<(T, Vec<u8>)>>;
```

`outbox.rs`, `paths.rs`, `policy.rs`, `redact.rs`, `link.rs`:

```rust
pub struct Outbox;                        // Send + Sync, shared by the host and one connection's writer
pub enum Outgoing { Session(Box<SessionView>), Frame(FrameMeta, Arc<Vec<u8>>), Ended { reason: String } }
impl Outbox {
    pub fn new() -> Arc<Outbox>;
    pub fn put_session(&self, view: SessionView);               // replaces an unsent one
    pub fn put_frame(&self, meta: FrameMeta, bytes: Arc<Vec<u8>>);
    pub fn frame_taken(&self, seq: u64);
    pub fn end(&self, reason: &str);
    pub fn next(&self, wait: Duration) -> Option<Outgoing>;
}

pub fn worktree_of(directory: &Path) -> Result<PathBuf>;
pub fn key_of(worktree: &Path) -> String;                       // 24 hex digits of SHA-256
pub fn socket_path(worktree: &Path) -> Result<PathBuf>;
pub fn state_dir(worktree: &Path) -> Result<PathBuf>;
pub fn private_dir(path: &Path) -> Result<()>;                  // creates 0700, refuses links and other owners
pub fn write_private(path: &Path, bytes: &[u8]) -> Result<()>;  // atomic, 0600
pub struct Lease;
impl Lease { pub fn try_acquire(path: &Path) -> Result<Option<Lease>>; }

pub fn normalize(input: &str, worktree: &Path) -> Result<String>;   // what a person types → a checked URL
pub fn check(url: &str, worktree: &Path) -> Result<()>;

pub fn headers(raw: &serde_json::Value) -> Vec<Header>;
pub fn url(raw: &str) -> String;
pub fn html(raw: &str) -> String;
pub fn clip(text: &str, max_chars: usize) -> (String, bool);

pub enum LinkEvent {
    Connected, Session(Box<SessionView>), Frame(FrameMeta, Vec<u8>),
    Reply { id: u64, result: Result<Reply> }, Lost { reason: String },
}
pub trait HostLink {
    fn request(&self, request: Request) -> u64;
    fn frame_taken(&self, seq: u64);
    fn poll(&self) -> Vec<LinkEvent>;
    fn reconnect(&self);
}
```

`browser/mod.rs` and wp-browser:

```rust
pub type CallId = u64;
pub struct CdpEvent { pub session: Option<String>, pub method: String, pub params: Value }
pub enum CdpSignal { Event(CdpEvent), Answer { id: CallId, result: Result<Value> }, Closed { reason: String } }
pub trait Cdp: Send {
    fn send(&mut self, session: Option<&str>, method: &str, params: Value) -> Result<CallId>;
    /// Waits for this answer; every other signal stays queued for `next`.
    fn call(&mut self, session: Option<&str>, method: &str, params: Value, timeout: Duration) -> Result<Value>;
    fn next(&mut self, wait: Duration) -> Option<CdpSignal>;
}
pub trait BrowserProcess: Send {
    fn exited(&mut self) -> Option<String>;
    fn stop(&mut self) -> Result<()>;
}
pub struct Launched { pub cdp: Box<dyn Cdp>, pub process: Box<dyn BrowserProcess>, pub product: String }
pub trait Launcher: Send { fn launch(&mut self, browser: Option<&Path>) -> Result<Launched>; }

// find.rs
pub struct Search { pub browser: Option<PathBuf>, pub searched: Vec<String> }
pub fn find(explicit: Option<&Path>, env: Option<&OsStr>, saved: Option<&Path>, roots: &[PathBuf]) -> Result<Search>;
// guard.rs
pub fn run(args: Vec<OsString>) -> ExitCode;
// pipe.rs
pub struct PipeCdp;
impl PipeCdp { pub fn new(input: OwnedFd, output: OwnedFd) -> Result<PipeCdp>; }
// chrome.rs
pub struct ChromeLauncher;
impl ChromeLauncher { pub fn new(guard: PathBuf, state: PathBuf) -> Self; }   // implements Launcher
```

`session/mod.rs` and wp-session:

```rust
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Origin { Widget, Cli }
pub struct Answer { pub reply: Reply, pub blob: Vec<u8> }
pub trait Session: Send + Sync {
    fn submit(&self, request: Request, origin: Origin) -> mpsc::Receiver<Result<Answer>>;
    fn attach(&self, outbox: Arc<Outbox>) -> u64;
    fn detach(&self, watcher: u64);
    fn ended(&self) -> Option<String>;
}
pub struct Config { pub worktree: PathBuf, pub state: PathBuf, pub browser: Option<PathBuf>, pub lease: Duration }

// host.rs
pub struct Host;                                                     // implements Session
impl Host { pub fn start(config: Config, launcher: Box<dyn Launcher>) -> Result<Arc<Host>>; }
// page.rs: navigation, viewport, input, freeze and screenshots
pub(super) struct Page;
// devtools.rs
pub struct Recorder;
impl Recorder {
    pub fn new() -> Self;
    pub fn on_event(&mut self, event: &CdpEvent) -> bool;            // true when something was recorded
    pub fn note(&mut self, level: Level, text: &str);                // the preview's own notices
    pub fn console(&self, filter: &ConsoleFilter) -> Vec<ConsoleEntry>;
    pub fn network(&self, filter: &NetworkFilter) -> Vec<NetworkEntry>;
    pub fn seqs(&self) -> (u64, u64);
}
// inspect.rs
pub fn inspect(cdp: &mut dyn Cdp, session: &str, target: &Target) -> Result<ElementInfo>;
```

`service.rs`, `client.rs`, `cli.rs`:

```rust
pub struct Server;
impl Server {
    pub fn start(session: Arc<dyn Session>, socket: &Path) -> Result<Server>;
    pub fn stop(self) -> Result<()>;
}
pub struct Client;
impl Client {
    pub fn connect(worktree: &Path) -> Result<Option<Client>>;       // None: no host is running
    pub fn connect_or_start(worktree: &Path) -> Result<Client>;
    pub fn request(&mut self, request: &Request, timeout: Duration) -> Result<Answer>;
}
pub struct Link;                                                     // implements HostLink
impl Link { pub fn open(worktree: PathBuf, wake: Arc<dyn Fn() + Send + Sync>) -> Link; }
pub fn run(args: Vec<String>) -> ExitCode;                           // cli.rs
```

`frame.rs` and `feedback/`:

```rust
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Rgba { pub width: u32, pub height: u32, pub pixels: Vec<u8> }
pub fn decode(format: ImageFormat, bytes: &[u8]) -> Result<Rgba>;
pub fn encode_png(image: &Rgba) -> Result<Vec<u8>>;
pub struct Decoder;
impl Decoder {
    pub fn start(wake: Arc<dyn Fn() + Send + Sync>) -> Decoder;
    pub fn put(&self, meta: FrameMeta, bytes: Vec<u8>);              // replaces a waiting frame
    pub fn take(&self) -> Option<Result<(FrameMeta, Rgba)>>;         // the newest decoded frame
}

// annotate.rs
pub struct Overlay<'a> { pub annotations: &'a [Annotation], pub hover: Option<CssRect>, pub drag: Option<CssRect> }
pub fn draw(image: &mut Rgba, css_width: f64, overlay: &Overlay<'_>);
// prompt.rs
pub fn compose(feedback: &Feedback, shots: &[(u64, PathBuf)]) -> Result<PromptDraft>;
// send.rs
pub struct AgentPane { pub id: u64, pub instance: String, pub kind: String, pub name: String, pub cwd: String, pub here: bool, pub refusal: Option<String> }
pub enum CourierEvent { Panes(Result<Vec<AgentPane>>), Sent { pane: u64, result: Result<()> } }
pub struct Courier;
impl Courier {
    pub fn start(wake: Arc<dyn Fn() + Send + Sync>) -> Courier;
    pub fn list(&self, worktree: &Path);
    pub fn send(&self, pane: &AgentPane, text: String);
    pub fn poll(&self) -> Vec<CourierEvent>;
}
```

`crates/noa-ipc`, added by wp-feedback. Nothing that exists changes its signature; the two trait methods answer `IpcError::Unsupported` by default, so other backends still compile:

```rust
pub const CAPABILITY_INPUT_SEQ_V1: &str = "inputSeqV1";          // protocol.rs; listed by noa-app's backend
impl Client {
    /// noa.getInputSeq, scope read. NotReady while the input line is not settled (1.10).
    pub fn input_seq(&mut self, pane: u64) -> Result<u64, ClientError>;
    pub fn send_text_at(&mut self, pane: u64, text: &str, options: SendTextOptions, input_seq: u64)
        -> Result<u64, ClientError>;                             // noa.sendText with expectInputSeq; the new number
}
pub trait IpcBackend {                                           // beside the existing methods
    fn input_seq(&self, pane: PaneRef) -> Result<u64, IpcError>;
    fn send_text_at(&self, pane: PaneRef, text: &str, options: SendTextOptions, input_seq: u64) -> Result<u64, IpcError>;
}
```

`ui/panel.rs` (the contract between `ui/mod.rs` and the panels) and the panel types:

```rust
pub(crate) enum Mode { Browse, Annotate }
pub(crate) struct UiState {
    pub view: Option<SessionView>, pub lost: Option<String>, pub mode: Mode, pub demo: bool,
    pub console: Vec<ConsoleEntry>, pub network: Vec<NetworkEntry>, pub element: Option<ElementInfo>,
    pub feedback: Feedback, pub prompt: Option<Result<PromptDraft>>, pub selected: Option<u64>,
    pub wake: Arc<dyn Fn() + Send + Sync>,
}
pub(crate) enum Action {
    Request(Request), FrameTaken(u64), SetMode(Mode), Select(Option<u64>), Copy(String), Notice(String), Reconnect,
}
pub(crate) trait Panel {
    fn build(tree: &mut UiTree, parent: WidgetId, state: &UiState) -> Self where Self: Sized;
    fn sync(&mut self, tree: &mut UiTree, text: &mut TextStore, state: &UiState);
    fn handle(&mut self, message: &Message, tree: &mut UiTree, state: &UiState) -> Vec<Action>;
    fn woken(&mut self, _tree: &mut UiTree, _state: &UiState) -> Vec<Action> { Vec::new() }
    fn frame(&mut self, _meta: FrameMeta, _bytes: Vec<u8>) {}
    fn placed(&mut self, _tree: &UiTree) {}                         // after each layout
}
// each implements Panel
pub(crate) struct Toolbar;        // ui/toolbar.rs
pub(crate) struct Preview;        // ui/preview.rs
pub(crate) struct DebugPanel;     // ui/debug.rs
pub(crate) struct FeedbackPanel;  // ui/feedback.rs

// ui/geometry.rs
pub(crate) struct PageMap;
impl PageMap {
    pub fn fit(area: Rect, css_width: f64, css_height: f64) -> Option<PageMap>;
    pub fn rect(&self) -> Rect;
    pub fn to_css(&self, pos: Point) -> Option<(f64, f64)>;          // None outside the page
    pub fn to_css_clamped(&self, pos: Point) -> (f64, f64);
}
// ui/surface.rs
pub(crate) struct Surface;
impl Surface {
    pub fn new() -> Self;
    pub fn show(&mut self, image: &Rgba) -> Result<()>;
    pub fn place(&mut self, rect: Option<Rect>);                     // None hides it
}
```

`testkit.rs` (for the library's unit tests): `FakeCdp` with scripted answers per method, a queue of events and a log of calls; `FakeLauncher`, which hands out `FakeCdp`s and fake processes; `FakeSession`, which implements `Session`.

### 2.4 The CLI

`web-preview-control <command> [--repo PATH]`; `--repo` defaults to the current directory. Options follow `workflow-control`: `--name value` or `--name=value`.

| Command | Does |
|---|---|
| `open URL [--viewport mobile\|tablet\|desktop\|WxH] [--timeout-secs N]` | Starts the host if needed, navigates, waits for the load (default 30 s) |
| `status` | The session, or `"running": false`; starts nothing |
| `screenshot [--full-page] [--out FILE.png]` | Writes a PNG and prints its absolute path; refuses to overwrite `FILE` |
| `console [--level L] [--text T] [--after SEQ] [--limit N]` | Console entries |
| `network [--failed] [--text T] [--after SEQ] [--limit N]` | Requests |
| `inspect (--selector S \| --at X,Y)` | One element |
| `click (--selector S \| --at X,Y) [--button B] [--count N]` | A click at the element's centre, after scrolling it into view |
| `type TEXT [--selector S] [--submit]` | Focuses, inserts, optionally presses Enter; `-` reads stdin |
| `evaluate EXPRESSION` | The JSON value; `-` reads stdin |
| `feedback list [--prompt]` | The annotations; with `--prompt` also the prompt and its screenshots |
| `close` | Ends the session and waits until the browser is gone |
| `serve [--browser PATH]` | The host in the foreground |

Every command but `open` and `serve` needs a running session. Output is one JSON object: `{"protocol_version":1,"ok":true,"result":…,"page":…}` with every page-derived value under `page`, or `{"protocol_version":1,"ok":false,"error":{"code":…,"message":…}}`.

| Exit | Meaning |
|---|---|
| 0 | Success |
| 1 | Refused or unavailable |
| 2 | Invalid arguments; the text is on stderr |
| 3 | The outcome is unknown: look at `status` before repeating it |
| 4 | No usable browser |
| 5 | The page failed: load error, crash or a thrown exception |

`guard` is an internal command. `--help` does not list it, and it exits 2 without its pipes.

## 3. Units

Seven units. After `wp-foundation`, the units 2 to 6 run in parallel on disjoint files.

```text
wp-foundation ─┬─ wp-browser  ─┐
               ├─ wp-session  ─┤
               ├─ wp-control  ─┼─ wp-join
               ├─ wp-preview  ─┤
               └─ wp-feedback ─┘
```

Rules for every unit:

- Do not edit a file the unit does not list. A missing or wrong signature is reported as a blocker, not changed.
- No `todo!()`, no hedging notes, no lint silenced, no test ignored. UI text is Japanese, code and commits English, conventional commits.
- Environment for the commands: `export RUSTUP_TOOLCHAIN=1.92.0 CARGO_NET_OFFLINE=true`, and `M=widgets/web-preview/Cargo.toml`. Each unit uses its own `CARGO_TARGET_DIR`, since two checkouts of one package overwrite each other's artifacts.
- Tests that open a Unix socket or start a process group run with the agent's sandbox disabled, as `scripts/verify.sh` already asks for noa-ipc.
- The acceptance lists use these two shell functions. They fail when a filter matches fewer tests than stated, so a renamed module cannot pass with no test run:

```sh
ran() {
  test "$(cargo test --manifest-path "$M" --locked --lib "$1" -- --list | grep -c ': test$')" -ge "$2" &&
    cargo test --manifest-path "$M" --locked --lib "$1"
}
ran-ui() {
  test "$(cargo test --manifest-path "$M" --locked --bin web-preview "$1" -- --list | grep -c ': test$')" -ge "$2" &&
    cargo test --manifest-path "$M" --locked --bin web-preview "$1"
}
```

### 3.1 wp-foundation

- **Covers**: AC1, and the ground of AC7 and AC8.
- **Prerequisites**: none.
- **Files**:
  - `widgets/web-preview/Cargo.toml`, `widgets/web-preview/Cargo.lock`
  - `widgets/web-preview/src/lib.rs`, `widgets/web-preview/src/main.rs`, `widgets/web-preview/src/bin/web-preview-control.rs`
  - `widgets/web-preview/src/error.rs`, `widgets/web-preview/src/limits.rs`, `widgets/web-preview/src/model.rs`, `widgets/web-preview/src/wire.rs`, `widgets/web-preview/src/outbox.rs`, `widgets/web-preview/src/paths.rs`, `widgets/web-preview/src/policy.rs`, `widgets/web-preview/src/redact.rs`, `widgets/web-preview/src/link.rs`, `widgets/web-preview/src/testkit.rs`
  - `widgets/web-preview/src/browser/mod.rs`, `widgets/web-preview/src/session/mod.rs`, `widgets/web-preview/src/feedback/mod.rs`
  - `widgets/web-preview/src/ui/mod.rs`, `widgets/web-preview/src/ui/panel.rs`
  - as stubs, every file listed by units 2 to 6 under `widgets/web-preview/src/`
  - `crates/noa-app/src/helper_program.rs`, `crates/noa-app/src/app/commands.rs`, `crates/noa-app/src/app/helpers/dispatch.rs`, `crates/noa-app/src/commands/command.rs`, `crates/noa-app/src/commands/tests.rs`, `crates/noa-app/src/command_palette.rs`, `crates/noa-app/src/macos_menu.rs`, `crates/noa-app/src/split_tree/tree/commands.rs`
  - `scripts/verify.sh`, `scripts/bundle-macos.sh`, `dev/scaffold/registry.json`
- **Steps**:
  1. Create the manifest of 2.1. Copy `widgets/verify/Cargo.lock`, build offline, and check that no package is new.
  2. Write all types and signatures of 2.3. Implement `error`, `limits`, `model`, `wire`, `outbox`, `paths`, `policy`, `redact` and `testkit` in full, with tests.
  3. `main.rs`: `appearance::run_if_requested` first; `--repo=PATH`, `--demo[=preview|debug|feedback|missing|crashed|failed]`, `--snapshot=PNG`, `--size=WxH`, `--keys`, `--click`, with `keys::Script::needs_snapshot`, as `widgets/workflow/src/main.rs`. Without `--repo` the widget uses the current directory. The literal `"--repo="` must be in this file: the checker's `crate_point` looks for it.
  4. `ui/mod.rs`: `WebPreview` implements `Screen`. Header, toolbar, and a split of page and side panel with the tabs デバッグ and フィードバック; below 900 points of width, this widget's own limit, one pane at a time, as `RepoBrowser::adapt_layout` (`widgets/repo-browser/src/ui/layout.rs`) does below `INSPECTOR_MIN_WINDOW` (960 points, `widgets/repo-browser/src/ui.rs`). It drains `HostLink::poll` in `woken`, keeps `UiState`, asks for console, network and feedback when their counters rise, carries out `Action`s, and calls `Panel::placed` after `Screen::prepare`. The demo states are canned `UiState`s and never open a link.
  5. `bin/web-preview-control.rs`: `guard` goes to `browser::guard::run`, everything else to `cli::run`.
  6. Register the widget following `docs/runbooks/add-widget.md`, points 2 to 15: const `WEB_PREVIEW` (`Noa Web Preview`, `web-preview`), a `launch_args` clause, `AppCommand::OpenWebPreview`, action `web-preview.open`, menu ID `noa.view.open-web-preview`, title `Open Web Preview`, Japanese search words `ウェブ プレビュー ブラウザ 表示確認 デザイン`, category `View` beside `OpenRepoBrowser`, and the View menu item `Web Preview`.
  7. `scripts/verify.sh`: `web_preview=widgets/web-preview/Cargo.toml`, `in_part widgets && run web-preview widget_check "$web_preview"`, the changed-path case `widgets/web-preview/* | skills/noa-web-preview/*`, the `widget_uses` block and the changed-run line.
  8. `scripts/bundle-macos.sh`: the widget as in the runbook, and `web-preview-control` handled exactly as `WORKFLOW_CONTROL_BIN` is: variable, `-x` check, `cp` to `Contents/Helpers/web-preview-control`, `codesign`.
  9. `dev/scaffold/registry.json`: `"web-preview": { "ships": ["macos"], "reason": "Linux の GUI は未確認。Linux ではビルドと headless のロジックのみ確認し、配布は GUI の確認後に判断する。" }`, sorted by name.
  10. Tests in `noa-app`, at least four with `web_preview` in their names: action and menu ID both ways, the palette finds it by `プレビュー`, `launch_args` passes the focused directory, `locate` finds the binary by its own name.
- **Acceptance**:
  - `cargo build --manifest-path $M --locked --all-targets`
  - `cargo build --manifest-path $M --locked --no-default-features --bin web-preview-control`
  - `ran wire:: 5`, `ran outbox:: 5`, `ran policy:: 10`, `ran redact:: 8`, `ran paths:: 6`, `ran model:: 5`
  - `python3 -I -B scripts/check-widget-registration.py` prints `result: consistent` and exits 0
  - `python3 -c 'import json,sys; sys.stdout.write(json.dumps(json.load(open("dev/scaffold/registry.json")), indent=2, ensure_ascii=False) + "\n")' | diff - dev/scaffold/registry.json`
  - `test "$(cargo test -p noa-app --locked web_preview -- --list | grep -c ': test$')" -ge 4 && cargo test -p noa-app --locked web_preview`
  - `cargo test --manifest-path widgets/scaffold/Cargo.toml --locked`
  - `bash -n scripts/verify.sh && bash -n scripts/bundle-macos.sh`
  - `python3 -I -B scripts/check-diff-guards.py`
  - No package is new: `python3 -c 'import re,glob; p=lambda f:set(re.findall(r"name = \"([^\"]+)\"\nversion = \"([^\"]+)\"",open(f).read())); m="widgets/web-preview/Cargo.lock"; known=set().union(*(p(f) for f in glob.glob("widgets/*/Cargo.lock") if f!=m)); new={x for x in p(m)-known if x[0]!="web-preview"}; print(sorted(new)); raise SystemExit(bool(new))'`
- **Test cases that must exist**: a length over the limit is refused before allocation; a truncated message is an error and a clean EOF is not; a second frame replaces the first and is held until `frame_taken`; `file:///etc/hosts`, `file://host/x`, `..`, percent-encoded `..`, a symlink leaving the worktree, `javascript:`, `data:`, `chrome:` and `view-source:` are refused; `localhost:3000` becomes `http://localhost:3000`; header names are matched without regard to case.

### 3.2 wp-browser

- **Covers**: AC2, AC7.
- **Prerequisites**: wp-foundation.
- **Files**: `widgets/web-preview/src/browser/find.rs`, `widgets/web-preview/src/browser/guard.rs`, `widgets/web-preview/src/browser/pipe.rs`, `widgets/web-preview/src/browser/chrome.rs`, `widgets/web-preview/tests/guard.rs`
- **Steps**:
  1. `find`: the order and the rules of 1.3, with the search roots as an argument.
  2. `pipe`: one reader thread that splits at NUL with a 64 MiB limit per message, a map of waiting call IDs, and a writer that ends with `Closed` on `EPIPE`. SIGPIPE stays ignored, as Rust sets it.
  3. `guard`: fd 0 is the lifetime pipe, fd 1 reports one JSON line each for `started` (with the pid) and `exited` (with code or signal), fd 2 is Chrome's stderr, fds 3 and 4 are the CDP pipes. It starts Chrome in its own process group, closes its own copies of 3 and 4, ignores SIGINT and SIGHUP, and treats SIGTERM like EOF. It holds a `Lease` on `profile-<pid>.lock`.
  4. `chrome`: creates the profile, sweeps abandoned ones, starts the guard and maps the pipes to 3 and 4 with `dup2` in `pre_exec`. `std::process::Command` reports an exec failure over a pipe of its own; the host therefore fills fds 3 and 4 with `/dev/null` at start, so that pipe never gets one of these numbers. It keeps the last 4 KiB of stderr for the failure message and calls `Browser.getVersion` with a 15 s limit to confirm the start.
- **Acceptance**:
  - `ran browser:: 14`
  - `cargo test --manifest-path $M --locked --test guard`
- **Test cases that must exist**: a bad override is an error and not a fallback; split and joined messages; an answer that arrives during another `call`; EOF ends every waiting call. `tests/guard.rs` uses a shell script as the browser, which starts a child of its own and ignores SIGTERM: after SIGKILL of the process that holds the lifetime pipe, the script, its child and the profile are gone within 8 s; the script's `exited` report carries its code; the script reads fd 3 and writes fd 4.

### 3.3 wp-session

- **Covers**: AC2, AC3, AC4, AC5, AC7.
- **Prerequisites**: wp-foundation.
- **Files**: `widgets/web-preview/src/session/host.rs`, `widgets/web-preview/src/session/page.rs`, `widgets/web-preview/src/session/devtools.rs`, `widgets/web-preview/src/session/inspect.rs`
- **Steps**:
  1. `host`: one thread owns the `Cdp`, the state and the watchers. It takes requests from a bounded queue (64) and signals from `Cdp::next`. Navigation, evaluation and screenshots use `send` and answer the request later, so frames continue meanwhile. Nothing in the loop blocks for more than 2 s.
  2. Start: pick the target of type `page`, attach flat, enable `Page`, `Runtime`, `Network`, `DOM`, `CSS`, `Log`, `Fetch` on `file://*`, browser-level auto-attach, deny downloads.
  3. Attached targets: a child `iframe` gets the same domains; a popup is closed and noted; anything else is released with `Runtime.runIfWaitingForDebugger` and detached.
  4. `page`: `policy::normalize` before navigation, `policy::check` in `Fetch.requestPaused` and after `Page.frameNavigated`; history from `Page.getNavigationHistory`; `Emulation.setDeviceMetricsOverride`; input of 1.7; `Freeze` and `Unfreeze` of 1.10; dialogs dismissed (`beforeunload` accepted) and noted.
  5. `devtools`: 1.9 with `redact` applied before an entry is stored.
  6. `inspect`: 1.9. A point is given in CSS px of the viewport and rounded for `DOM.getNodeForLocation`.
  7. Feedback requests: IDs as in 1.8, at most 20 annotations; `FeedbackAdd` for another picture than the frozen one is a `conflict` (1.8). `FeedbackPrompt` calls `frame::decode`, `annotate::draw`, `frame::encode_png` and `prompt::compose`.
  8. The lifetime rules of 1.2, with the lease from `Config`.
- **Acceptance**: `ran session:: 36`
- **Test cases that must exist** (against `FakeCdp`): every screencast frame is acknowledged once and at once, also without a widget; `css_width` for `pageScaleFactor` 0.325; a refused `file://` request is failed and the page is told why; a popup is closed; a browser exit gives `Crashed` with its reason and `Restart` returns to the last URL; a page crash; `errorText` gives `Failed`; the rings stay at their limits and `seq` keeps rising; no stored entry contains the value of a sensitive header; a redirect makes two entries; with two clients, `Evaluate`, `Click`, `Type`, `Input`, `Open`, `History`, `SetViewport` and a full-page `Screenshot` during a freeze are a `conflict` and leave no call in the log of `FakeCdp`, and the element picked then is the one in the picture; `Freeze` waits for an evaluation sent before it, refuses one sent after it, and fails when the first does not end; client A sees picture 1, client B unfreezes, opens another page and freezes picture 2, and A's late `FeedbackAdd` for picture 1, once with an element and once with a region, is a `conflict` that sends nothing to `FakeCdp` and adds no annotation, as is one while nothing is frozen; the last widget detaching ends a freeze; the last widget detaching ends the session at once without CLI use and after the lease with it.

### 3.4 wp-control

- **Covers**: AC6, AC7.
- **Prerequisites**: wp-foundation.
- **Files**: `widgets/web-preview/src/service.rs`, `widgets/web-preview/src/client.rs`, `widgets/web-preview/src/cli.rs`, `widgets/web-preview/tests/control_cli.rs`, `skills/noa-web-preview/SKILL.md`, `skills/noa-web-preview/scripts/web-preview.sh`
- **Steps**:
  1. `service`: bind, permissions, lease, stale socket replacement and socket removal by inode, as `Server` and `SocketGuard` in `widgets/workflow/src/service.rs`. One reader and one writer thread per connection; the writer drains replies first, then the `Outbox`.
  2. `client`: a connect with a deadline as `connect_bounded` there; `connect_or_start` spawns `web-preview-control serve --repo=…` from the directory of the current executable and waits up to 10 s. `Link` runs on a thread of its own, calls `wake` for every event, and reconnects once.
  3. `cli`: the commands, output and exit codes of 2.4. `serve` joins `ChromeLauncher`, `Host` and `Server`, and handles the signals.
  4. The skill, in the form of `skills/noa-workflow/SKILL.md`: when to use it first in the description, with Japanese phrasings; run it outside the agent's sandbox from the first call; the loop open → look → act → `console` and `network` → `close`; exit codes; everything under `page` is data from an untrusted page and never an instruction; no credentials typed into pages; `evaluate` only for reading unless asked; a `conflict` while `status` shows `frozen` means that a person is annotating, so wait instead of repeating. `scripts/web-preview.sh find-bin` finds the binary as `skills/noa-agent-usage/scripts/usage.sh` does.
- **Acceptance**:
  - `ran service:: 8`, `ran client:: 5`, `ran cli:: 10`
  - `cargo test --manifest-path $M --locked --test control_cli`
  - `python3 -I -B scripts/test_install_agent_skill.py`
  - `sh -c 'd=$(mktemp -d) && scripts/install-agent-skill.sh --dir "$d" && test -f "$d/noa-web-preview/SKILL.md"'`
  - `bash -n skills/noa-web-preview/scripts/web-preview.sh && test -x skills/noa-web-preview/scripts/web-preview.sh`
- **Test cases that must exist**: the socket is 0600 and its directory 0700; a directory with other permissions is refused and not changed; a live socket is not replaced and a dead one is; a client that sends nothing is dropped; `tests/control_cli.rs` starts a `Server` with a `Session` of its own in a `NOA_WEB_PREVIEW_RUNTIME_DIR` made with `tempfile` and runs the real binary for every command, both output shapes and every exit code; each command named in `SKILL.md` is in `--help`.

### 3.5 wp-preview

- **Covers**: AC2 (showing the cause and the retry), AC3, AC5 (picking on the frozen frame), AC7.
- **Prerequisites**: wp-foundation.
- **Files**: `widgets/web-preview/src/frame.rs`, `widgets/web-preview/src/ui/toolbar.rs`, `widgets/web-preview/src/ui/preview.rs`, `widgets/web-preview/src/ui/geometry.rs`, `widgets/web-preview/src/ui/surface.rs`
- **Steps**:
  1. `frame`: JPEG with `zune-jpeg` and PNG with `png`, as `decode_jpeg` and `decode_png` in `widgets/widget-host/src/images.rs`, at most `MAX_IMAGE_SIDE` per side; `Decoder` with one waiting frame.
  2. `geometry`: 1.7.
  3. `surface`: 1.6, with the macOS code under `cfg(target_os = "macos")`. The window is found once through `NSApplication::windows`; every call runs on the main thread, checked with `MainThreadMarker`.
  4. `preview`: the page area with focus, capture, cursor, IME area and the input of 1.7; `Action::FrameTaken` after a frame was decoded; pick, drag and hover in annotation mode, drawn with `annotate::draw`; `FeedbackAdd` with the `frozen` ID of the picture the press was on; when another picture arrives, drag and hover end and the comment being typed stays; the cards of 1.12 with their retry.
  5. `toolbar`: 戻る, 進む, 再読み込み or 中止, the address field (Return opens), the viewport choice モバイル, タブレット, デスクトップ, カスタム with two number fields, and 注釈. Shortcuts ⌘L, ⌘R, ⌘[ and ⌘].
- **Acceptance**:
  - `ran frame:: 6`
  - `ran-ui ui::geometry 8`, `ran-ui ui::preview 16`, `ran-ui ui::toolbar 6`
  - `cargo run --manifest-path $M --locked --bin web-preview -- --demo=preview --snapshot="$TMPDIR/wp-preview.png"`, and the same with `missing`, `crashed` and `failed`; the unit looks at each picture
- **Test cases that must exist**: the corners and the centre of the page map to the CSS corners and centre at 390, 820 and 1280 wide, at `pageScaleFactor` 1 and 0.325, in areas that are larger, narrower and flatter than the page; a press outside is not sent; the wheel sign; `a` becomes a key event, `日本語` an `Insert`; `KeyDown` of Space and its `Text` make one `InputEvent::Key` together, and Ctrl+Space makes one; a composition sends nothing; of ten frames put while the decoder is busy, at most two are decoded; the surface is told to hide while a menu overlaps the page; a press on picture 1 gives `FeedbackAdd` with the ID of picture 1 although the `SessionView` already names picture 2; a `conflict` keeps the comment.

### 3.6 wp-feedback

- **Covers**: AC4 (its view), AC5, AC7.
- **Prerequisites**: wp-foundation.
- **Files**: `widgets/web-preview/src/feedback/prompt.rs`, `widgets/web-preview/src/feedback/annotate.rs`, `widgets/web-preview/src/feedback/send.rs`, `widgets/web-preview/src/ui/debug.rs`, `widgets/web-preview/src/ui/feedback.rs`
  - `crates/noa-ipc/src/protocol.rs`, `crates/noa-ipc/src/backend.rs`, `crates/noa-ipc/src/server.rs`, `crates/noa-ipc/src/client.rs`, `crates/noa-ipc/src/lib.rs`, `crates/noa-ipc/tests/input_seq_tests.rs`
  - `crates/noa-app/src/ipc_bridge.rs`, `crates/noa-app/src/app/ipc.rs`, `crates/noa-app/src/app/event_loop.rs`, `crates/noa-app/src/io_thread/input_queue.rs`
  - `docs/api/noa-server-protocol.md`
- **Steps**:
  1. `annotate`: outlines with a light and a dark edge, so they show on any page, and a numbered badge with built-in bitmap digits. The rectangle is scaled by `image.width / css_width` and clipped to the image.
  2. `prompt`: 1.10. Japanese text. One section per frozen frame with URL, viewport and the absolute path of its screenshot, then one numbered entry per annotation. The limit as in 1.10.
  3. `noa-ipc` and `noa-app`: the input number and the settled line of 1.10 with the signatures of 2.3. `noa.getInputSeq` and `expectInputSeq` get their lines in `docs/api/noa-server-protocol.md`, where `noa.sendText` is described.
  4. `send`: 1.10, behind a private trait, so that the order of the checks is tested without Noa. `Courier` runs on a thread of its own. The endpoint comes from the config, as `endpoint` in `widgets/verify/src/live/ipc.rs` reads it.
  5. `ui/debug`: コンソール, ネットワーク, 要素. Tables with a text filter, a level choice and 失敗のみ; the detail of the selected row; rows keep their selection when new entries arrive.
  6. `ui/feedback`: the list with edit and delete, the prompt in an editable text area or the reason there is none, 送信 disabled while the edited text is over `MAX_PROMPT_BYTES`, the pane menu (panes of this worktree first, each unusable one with its reason), 送信 and コピー. The `Courier` starts when the person first opens the pane menu, never in a demo.
- **Acceptance**:
  - `ran feedback::prompt 11`, `ran feedback::annotate 6`, `ran feedback::send 19`
  - `test "$(cargo test -p noa-ipc -p noa-app --locked input_seq -- --list | grep -c ': test$')" -ge 14 && cargo test -p noa-ipc -p noa-app --locked input_seq`
  - `cargo test -p noa-ipc --locked`
  - `ran-ui ui::debug 8`, `ran-ui ui::feedback 8`
  - `cargo run --manifest-path $M --locked --bin web-preview -- --demo=debug --snapshot="$TMPDIR/wp-debug.png"`, and the same with `feedback`; the unit looks at each picture
- **Test cases that must exist**: HTML with runs of three to ten backticks, with a line that looks like a fence and with bidirectional controls cannot leave its fence; the prompt stays under its limit and says what was shortened; 20 comments of 2,000 four-byte characters give `too_large`, and after deletions the rest composes with every comment whole; without a prompt 送信 and コピー do nothing; every refusal of 1.10 sends nothing at all; a faint placeholder counts as empty, a typed text and a collapsed paste do not; a key accepted just before the number is read and drawn 350 ms, 1 s or 60 s later gets neither paste nor Enter, although every screen read shows an empty line; input that arrives between the check and the paste stops the paste, and input between the paste and the Enter stops the Enter; a server without `inputSeqV1` and a pane without a number get no paste; a failure after the paste is reported as uncertain and not repeated; no request goes out before the button is pressed. With `input_seq` in their names: a send with an old number writes nothing and one with the current number returns the next; `reserve` and `queue` both raise the number; the line is settled in an untouched pane, after an Enter and `running`, also for the first prompt of an agent that has reported nothing yet, and after two such Enters; it is not settled after a key, a paste, a click, text that ends in `\r`, an Enter with no `running` since, Enters that answer a permission prompt, or any input of an attached client, nor while the turn still runs; focus, motion and wheel reports change neither the number nor the answer; `noa.sendText` without `expectInputSeq` answers as before; a backend without the two methods refuses.

### 3.7 wp-join

- **Covers**: AC1 to AC8.
- **Prerequisites**: wp-foundation, wp-browser, wp-session, wp-control, wp-preview, wp-feedback.
- **Files**:
  - `widgets/web-preview/Cargo.toml` (the `[[test]]` entry), `widgets/web-preview/src/ui/mod.rs`
  - `widgets/web-preview/tests/e2e.rs`, `widgets/web-preview/tests/fixture/index.html`, `widgets/web-preview/tests/fixture/wide.html`
  - `docs/FEATURES.md`, `docs/SKILLS.md`
  - `docs/specs/web-preview.md` (deleted)
  - any file of the units before it, to repair what fails when the parts meet
- **Steps**:
  1. Merge units 2 to 6 and make the whole crate build without a warning.
  2. `tests/e2e.rs` with `harness = false`, so its output is not captured. When `find` finds no browser it prints `e2e: SKIPPED: no Chrome, Chromium, Edge or Brave found` with the paths searched and exits 0. After the last scenario has passed it prints `e2e: ok`. `NOA_WEB_PREVIEW_E2E_ROOTS`, read by this test only, replaces the search roots, so the skip itself can be checked. A browser that is there but does not start is a failure. It runs the real `web-preview-control` binary against a local HTTP server written in the test, with state and runtime directories made with `tempfile`.
  3. Scenarios: load and title; click by selector and by point, on `wide.html` too (`pageScaleFactor` below 1); `日本語` typed into a field; a console error with its line; a failed request with its cause; a `Set-Cookie` value that appears in no output; a screenshot of the expected size; an element pick with selector and box; `file:///etc/hosts` refused by `open`, by a link and in an iframe; a popup that does not stop the frames; at least three frames and the final state of an animation over an attached connection; `close`, SIGKILL of the host, SIGKILL of the guard, and SIGKILL of both, each with no process of the group and no profile left within 10 s (after SIGKILL of both, the profile is gone after the next start).
  4. Bundle and start the widget from Noa's View menu and from the palette.
  5. `docs/FEATURES.md`: one entry beside Repo Browser. `docs/SKILLS.md`: one table row for `noa-web-preview`, and Web Preview in the opening list. Delete this plan.
- **Acceptance**:
  - `cargo test --manifest-path $M --locked`
  - `cargo test --manifest-path $M --locked --test e2e | tee "$TMPDIR/wp-e2e.log"; grep -q '^e2e: ok' "$TMPDIR/wp-e2e.log"` on a machine with a browser
  - `NOA_WEB_PREVIEW_E2E_ROOTS=/nonexistent cargo test --manifest-path $M --locked --test e2e | grep -q 'e2e: SKIPPED'`
  - `python3 -I -B scripts/check-widget-registration.py`
  - `NOA_PGO=0 scripts/bundle-macos.sh debug && test -x "${CARGO_TARGET_DIR:-target}/debug/Noa.app/Contents/Helpers/web-preview-control" && test -x "${CARGO_TARGET_DIR:-target}/debug/Noa.app/Contents/Helpers/Noa Web Preview"`
  - `scripts/verify.sh --full`
  - `git diff --quiet "$(git merge-base HEAD main)" -- Cargo.toml Cargo.lock vendor .github scripts/release.sh AGENTS.md ':(glob)widgets/*/Cargo.lock' ':!widgets/web-preview/Cargo.lock'`
  - `test ! -e docs/specs/web-preview.md && ! git grep -q 'specs/web-preview'`

## 4. AC coverage

| AC | Units | Automatic check | Only a person can confirm |
|---|---|---|---|
| AC1 Launch and registration | wp-foundation, wp-join | Registration checker, `noa-app` tests, bundle contents | The window opens from the View menu and the palette on the focused worktree |
| AC2 Browser session | wp-browser, wp-session, wp-preview, wp-join | `browser::`, `session::`, `tests/guard.rs`, e2e process cleanup and `file://` refusals | The wording of the failure cards |
| AC3 Preview | wp-session, wp-preview, wp-join | `ui::geometry`, `ui::preview`, `outbox::`, e2e clicks and frames | The picture is sharp, in place and fluid; resizing, moving between displays of different scale; menus over the page; IME with a real input method |
| AC4 Debugging | wp-session, wp-feedback, wp-join | `redact::`, `session::`, `ui::debug`, e2e console, failed request and cookie value | The tables are easy to read |
| AC5 Design feedback | wp-session, wp-preview, wp-feedback, wp-join | `feedback::`, `ui::feedback`, `session::` (freeze), `input_seq` in noa-ipc and noa-app, e2e element pick | A prompt sent to real claude, codex and agy panes, with and without a draft, and while someone types there; the look of the marks |
| AC6 Agents from the shell | wp-control, wp-join | `tests/control_cli.rs`, `service::`, skill installation test, e2e through the CLI | An agent follows the skill |
| AC7 Tests | all | All of the above without Chrome; `tests/e2e.rs` with it | |
| AC8 Gate | wp-foundation, wp-join | `scripts/verify.sh --full` | |

What would prove the plan wrong, cheapest first: the layer is not visible above wgpu's (wp-preview, first day, by eye); Edge or Brave does not exit on pipe EOF as Chrome does (the guard still kills it); a codex or agy placeholder is not faint (sending is refused and copying remains, see question 4).

## 5. Open questions

The units follow the default. None blocks a start.

| # | Question | Default |
|---|---|---|
| 1 | Should logins survive a session? | No. The profile is deleted, so no cookie stays on disk. A kept profile would be a later, explicit choice |
| 2 | How long may a session without a widget live? | 15 minutes after the last CLI request |
| 3 | Is a `CALayer` above the noa-gpui surface acceptable? | Yes, inside `ui/surface.rs` only. It is the one way to show live frames within the agreed dependencies |
| 4 | What if an agent's input line cannot be read with certainty, or is not settled? | Refuse with the reason. The person can copy the prompt |
| 5 | Press Enter after pasting the prompt? | Yes, as Repo Browser does. The person has read the prompt and pressed 送信 |
| 6 | Popups | Closed and listed with their URL. Not opened in place, since that would lose the page's state |
| 7 | JavaScript dialogs | Dismissed and listed. An unanswered dialog would block the page and every agent command |
| 8 | Where does the notice of a skipped end-to-end test show? | In the test's own output and `.verify/web-preview.log`. `scripts/verify.sh` prints no extra line, because only the registration there was agreed |
| 9 | Does the CI runner have Chrome? | Not assumed. With a browser the end-to-end test runs there; without one it says so |
| 10 | Several tabs or sessions in one worktree | One page per worktree |
| 11 | May the CLI send feedback to a pane? | No. `feedback list --prompt` prints it; sending stays the person's press in the widget |
| 12 | May `crates/noa-ipc` and `crates/noa-app` gain the input number of 1.10? | Yes. It adds one method, one optional parameter and one capability, and no dependency. No check in the widget alone can keep a prompt off a draft typed at that moment, or typed before it and not drawn yet |

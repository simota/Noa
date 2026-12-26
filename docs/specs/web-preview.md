# Web Preview widget: implementation plan

| | |
|---|---|
| slug | web-preview |
| status | plan; deleted by unit `wp-join` once the code says it |
| as-of | 2026-12-23. Merged: `91d2a33e`. Open units checked against `9a2c46e9` (`wp-session`) and `54f04cd4` (`wp-preview`) |
| open | `wp-session`, `wp-preview`, `wp-marks`, `wp-input` and `wp-join`, one after the other, and `wp-send` beside them (3) |
| crate | `widgets/web-preview` (binaries `web-preview`, bundled as `Noa Web Preview`, and `web-preview-control`) |
| ships | macOS only |

Contents: [1 Architecture](#1-architecture) · [2 Modules and signatures](#2-modules-and-signatures) · [3 Units](#3-units) · [4 AC coverage](#4-ac-coverage) · [5 Open questions](#5-open-questions)

## 0. Findings that shape the design

### 0.1 Two premises of the request do not hold in the code

1. **There is no dynamic image path in noa-gpui 0.4.0.** `Renderer::create_image` is reachable only through `Setup` (`noa-gpui-platform-0.4.0/src/app.rs`), which `App::new` lends to the build closure once. `ImageStore` (`noa-gpui-render-wgpu-0.4.0/src/images.rs`) has `new`, `create` and `get`: nothing updates or frees a texture. The existing widgets work around it: `widgets/widget-host/src/main.rs` `upload` uploads every packaged image during setup, `widgets/verify/src/native_preview.rs` starts a separate process per enlarged image, and `widgets/verify/src/thumbnail.rs` `sample` paints at most 96×64 quads. None of them can show a live page. Decision: a `CALayer` above the widget's Metal layer (1.6).
2. **No widget looks for a draft in the target pane.** The guards in use are `SendTextOptions { refuse_shell, require_paste_mode }` (`crates/noa-ipc/src/client.rs`; used by `widgets/verify/src/live/ipc.rs` `IpcNoa::type_text`) and the agent's reported state (`Pane::reports_ready` in `widgets/verify/src/live/runner.rs`). `has_input` in `widgets/ember/src/agent/mod.rs` finds an input line but does not read what is in it. Decision: use the same guards, refuse unless the input line on the screen is empty, and look at the agent again before the Enter, as `send_steps` in `crates/noa-app/src/ctl.rs` does (1.10).

### 0.2 Measured on this machine

Throwaway probes against Google Chrome 159.0.8154.113 and noa-gpui 0.4.0 on macOS, 2026-12-22 and 23; the rows on ways to a file, on the device scale, on live frames and on the full page also against the installed Microsoft Edge 159. `wp-join` turns the Chrome rows into the end-to-end test.

| Question | Result | Consequence |
|---|---|---|
| Does `--remote-debugging-pipe` work (fd 3 in, fd 4 out, NUL-terminated JSON)? | Yes, with `--headless=new` | No TCP port is opened |
| Are Chrome's helper processes in its process group? | Yes, all of them | `killpg` reaches every process |
| What if both pipe ends close (owner killed)? | Chrome exits by itself, 0.35–3.3 s, no survivor | Second line of defence after the guard |
| What if only its input closes and its output is not read? | Still running after 10 s | The guard process must send SIGKILL |
| Does Chrome start inside an agent's sandbox? | No: `Failed to create a ProcessSingleton` (its socket directory is outside the allowed paths) | The end-to-end test runs unsandboxed, like the noa-pty tests |
| Who sets the device scale | With `Emulation.setDeviceMetricsOverride` alone at scale 2, an iframe of another process lays out at half its width and height (90×90 for 180×180), so most of it stays blank and picks inside miss; the override cannot be set on its session. With the launch flag `--force-device-scale-factor=2` and an override of 2 it lays out at its full size, and the picture, a click inside and the hit test agree, at 390×844, 820×1180, 1280×800, 600×700 and 3840×2160. Flag and override must be equal: 2 with 1, 1.5 or 3 is wrong | One scale, 2, for the flag and every override (1.3) |
| Size of a live frame with that flag, `maxWidth` and `maxHeight` 2560 | Twice the viewport: 780×1688 for 390×844. `Page.captureScreenshot` gives 780×1688 with and without the flag | The cast is bounded by the viewport, so the live view stays 1× and the frozen frame sharp (1.5) |
| `Page.startScreencast` with other bounds while a cast runs | The old bounds stay (390×561 for 820×1180). After `Page.stopScreencast`, the override and a new start, the frames have the size of the viewport, 2560×1440 for 3840×2160. One frame in between can still have the old proportions | Stop, change, start (1.5) |
| Input coordinates with that flag | CSS px as before: a press at 1000,500 of a 1200 px wide page at `pageScaleFactor` 0.325 arrives there | 1.7 holds unchanged |
| Full page picture of a page of 1200×10000 CSS px without a viewport tag at 390×844 | Its pixels are CSS px × 2, with and without the flag; `pageScaleFactor` does not enter. With a clip scale of 1 it is 2400×20000 and its lower end is not drawn; with 8192 ÷ 20000 it is 983×8192 and complete | The clip scale is computed without `pageScaleFactor` (3.3) |
| Frames when acknowledgements are held back | 3 frames for a 60-step animation; a late acknowledgement brings no newer frame, so the final state is never shown | Acknowledge to Chrome at once and drop stale frames ourselves |
| Frames when acknowledged at once | 60 for 60 steps | |
| Page without a viewport meta tag on a 390-wide mobile viewport | `pageScaleFactor` 0.325, `deviceWidth` 390; clicks, `DOM.getNodeForLocation` and `DOM.getBoxModel` all use CSS px (1200 wide) | `css = fraction × deviceWidth ÷ pageScaleFactor` |
| `metadata.deviceWidth` against the configured width | Can differ (756 against 768, a scrollbar) | Map with each frame's own metadata, never the configured viewport |
| `Fetch.enable` with `file://*` | Pauses documents, iframes, images and link clicks; `failRequest` stops them | Enforces the worktree limit |
| Ways from a page inside the file root to a file outside it, with `Fetch.enable` on `file://*` on the page and every child session | Image, style, preload, `object`, `embed` and `video` are paused and fail; images in `blob:`, `data:` and sandboxed frames load nothing. `importScripts` in a `blob:` worker and a `blob:` `SharedWorker` load no `file:` script, inside the root or outside. Without the `Fetch` rule the first six load | The rule on these sessions is the whole boundary (1.11) |
| What `git rev-parse --show-toplevel` answers (Git 2.98.0) | With no repository above it, it fails for a directory without `.git`, with an empty `.git`, with a `.git` file that leads nowhere, with a bare repository in `.git`, and inside the `.git` of a worktree. It names the top for a worktree, its subdirectories and a linked worktree. With an inherited `GIT_DIR` it names a directory outside every worktree | Git decides the file root, without inherited `GIT_*` variables (1.1) |
| `data:` and `blob:` content of an HTTP page under the same rule | Never paused. Images, a style sheet, a worker, child frames, `srcdoc` and a sandboxed frame work | Page-made content needs no rule |
| A page moves its main frame itself | To `data:`: Chrome refuses. To `blob:`: commits, and `Page.navigate` to `about:blank` then works; the `blob:` entry stays in the history | The host returns the page (1.11); 戻る skips such entries (1.8) |
| A failed load of the main frame | `Page.frameNavigated` arrives with the `url` `chrome-error://chromewebdata/` and the address in `unreachableUrl` | It is a failed load, not a move to another scheme |
| HTTP redirect to `file://` | Chrome refuses: `net::ERR_UNSAFE_REDIRECT` | |
| Which page a live frame shows around a navigation | A frame does not say. One frame of the old page arrived after `Page.frameNavigated` in 1 of 120 navigations, none after the first paint. When the cast is stopped and started again once the new document is shown (first paint, end of loading, or the commit of a page restored from the back/forward cache), every frame after the answer to the stop is of the new page and at least one comes, also from a page that stands still: 0 wrong of 200 navigations, 50 of them restored. A frame also came each time after `Page.stopLoading` before the answer to a navigation and a new start of the cast, 40 of 40 | A frame carries the number of its live stretch (1.8, J10) |
| `buttons` of `Input.dispatchMouseEvent` | The page sees exactly the bits sent with each event. With one bit per press and 0 at a release, a right click during a left drag tells the page `buttons` 2 and then 0, as if the left button were up; a wheel turn without the field says 0. With the bits of all buttons that stay down it sees 1, 3, 1 | Every mouse event names the other buttons that the page holds (1.7, J16) |
| A second `DOM.getDocument` | Ends every `nodeId` of the session (`Could not find node with given id`); a `backendNodeId` stays valid | Lookups and clicks by selector use the page one after the other, as `is_using_nodes` on the session branch does |
| A popup opens | The original page sends no frames until the popup is closed | Close every popup |
| Browser-level `Target.setAutoAttach` | Also attaches service workers of built-in extensions, paused, and the page the host has attached already. Does not reach iframes of another process: those arrive only when the page's session sets it too, and an iframe inside one only when that child session does | Disable extensions; release every target that is not a page; keep one session per target; set it on the browser, the page and every child session |
| `Page.setWebLifecycleState frozen` | Does not hold a page still: CSS animations and transitions go on, and `Page.captureScreenshot` wakes the page, so its scripts run again | Not used |
| `Page.waitForDebugger` | Timers, `requestAnimationFrame`, messages of workers and late images and style sheets wait until `Runtime.runIfWaitingForDebugger`; DOM queries, isolated worlds and screenshots still work. CSS, script and SVG animations and a smooth scroll go on. A `debugger` statement stops as much, but `Debugger.enable` first sends every script with its source map: 76 MB for 1,500 modules | Stops the scripts while annotating (1.10); evaluation still changes the DOM, so the host refuses it meanwhile (1.8). It is answered only when the page goes on, a refusal at once |
| A document arrives just before or during `Page.waitForDebugger` | It stays as it is, empty or half read, and its style sheets do not come. Until its first paint the picture shows the document before it or `Page.captureScreenshot` is not answered, and a hit test finds nothing: 30 of 216 freezes around an arrival were wrong or failed, for the page itself and for frames of the same and of other sites. When the hold begins after `Page.lifecycleEvent` `firstPaint` or the end of loading, 0 of 216 | A document is shown before it is held (1.10) |
| A form or a document that contains `<input name=attributes>` or the like | The element takes the place of the property, in an isolated world too | Properties of nodes are read through the getters of their prototypes |
| Ways to hold an animation | `playbackRate` 0 of the single animation: it goes on where it stood. `Animation.setPlaybackRate` 0: afterwards the time given to `requestAnimationFrame` stays behind the clock by the length of the freeze. `Animation.setPaused`: later changes of `animation-play-state` have no effect, and a reversed animation loses its place | Each animation is held by its own `playbackRate` (1.10) |
| A held animation of `transform` on a page that keeps its main thread busy | When the page is held soon after a `Screenshot`, every picture shows the box one frame (about 2.5 CSS px) ahead of `DOM.getBoxModel`, in 11 of 32 freezes. Once each held animation gets a slightly later `currentTime` (0.001 ms) after a first picture, in 0 of 40 | The held places are shown again before the picture that counts (1.10) |
| A frame is on its way to another document while the scripts are stopped | It commits all the same, so the picture shows the old document and a hit test finds the new one. With `Fetch.enable` on `Document` at the `Response` stage the answer is paused, redirects and failures too, and the old document stays until it is continued. What a service worker answers, `data:` and `blob:` are not paused. Status, `errorText`, forms, history and reload are as without the rule | The answer is withheld while annotating (1.10) |
| A frame sets out within a few ms of `Page.waitForDebugger` and commits after `Runtime.runIfWaitingForDebugger` | Its document can stay on `loading` for ever, with and without the rule on `Document`: 13 of 176 when resumed before the withheld answer is continued, 12 of 176 when the answer itself comes later. When it commits while the page still waits: 0 of 264 | The withheld answers are continued first, then the scripts (1.10) |
| Commands to the session of a frame that is itself on its way | Chrome holds them back until the navigation ends, so a withheld answer to it would never let the frame be held | The answer to a frame that has a session goes through until the picture is taken (1.10) |
| `DOM.getNodeForLocation` on a frame of another process | Names the `iframe` element and its `frameId`, which is the `targetId` of the child session. That session takes and gives CSS px of the frame's own viewport. On the page they start at the corner of the content box and are scaled by the `zoom` of `Page.getLayoutMetrics` ÷ the element's `currentCSSZoom`; checked with borders, padding, transforms, perspective, `zoom` and nested frames at device scale 1 and 2. In perspective the four corners of `DOM.getBoxModel` are no parallelogram, so the mapping is projective | An element inside is looked up in the child session and placed on the page (1.10) |
| A renderer is killed | `Target.targetCrashed` arrives | Distinguishes a page crash from a browser exit |
| `CALayer` added to the winit view's layer | The view is flipped (`isGeometryFlipped` is true), so a frame in logical points from the top left matches noa-gpui; the only sibling is wgpu's `RawWindowMetalLayer`; replacing a 640×400 image took 1.3 ms in a debug build | Confirms 1.6. The pixels on screen were not captured: a person confirms them |
| Lock file with the objc2 crates of 2.1 | No package that `widgets/verify/Cargo.lock` lacks. With default features, `objc2-app-kit` asks for `objc2-core-video`, which it lacks | `default-features = false` is required |

### 0.3 Why two units failed three times

`wp-preview`, 31 commits up to `54f04cd4`. The tests passed each time, because each replayed the sequence that a review had found; the one test with a model of its own (`what_the_log_allows`) covers which picture takes input, not what happens to a press.

1. **The right to input has two owners.** `PageArea::begun` holds `pressed`, `pressed_earlier`, `outlasts_a_release`, `moved` and `wheeled`; `Display::touch` holds `held`, `last_click`, `last_css`, `pointer`, `asked` and `marking`. Each ends in its own way, and copied values (`takes`, `turn`) keep the two in step. After `1feb5790` had made one state say which input a picture takes, ten more commits (`ee3d3f5c`, `29c50e79`, `ab6e78e4`, `799764a0`, `8a261f7e`, `debe5e51`, `c325b865`, `421555b0`, `be29eb96`, `567a741f`) each ended one more field at one more event. The open finding is of the same kind: `pressed_earlier` holds back every move until it is empty, also those of a button pressed since. The area also learns of a press only when the toolkit delivers it, so a press spent on closing a menu left a button down that no field knew of. Cure: one value with one table (1.7), which in the end sees every press of the window (J15) and whose inputs the host refuses once their stretch is over (J10).
2. **A window infers from the session's content which change is its own answer.** Session views are coalesced (`Outbox::put_session`), so the content cannot tell. `Toolbar::asked`, `SentMark::resembles`, `outdated_element`, and `minimum_feedback_revision` in `ui/mod.rs` are four such guesses. Cure: a request says only what the person changed and the host merges it (1.8), and the window is told what became of its own request, by the number of that request (2.3, `Asked`).

`wp-session`, 48 commits up to `9a2c46e9`:

3. **Secrets are looked for in the text made for display**, which has dropped names by then. Cure: judge what the browser sent, then make the text (1.11).
4. **The live checks ran at scale 1**, which no preset uses. Cure: there is one scale, and every live check runs at it (1.3).

### 0.4 Rejected alternatives

| Alternative | Why not |
|---|---|
| Widget owns Chrome, the CLI connects to the widget | The CLI must also work without the widget, so an owner outside the widget is needed anyway, and ownership would have to move between processes |
| `--remote-debugging-port` | Other local users and web pages can reach a loopback port |
| `noa_gpui_core::widgets::WebView` | The request rules out an embedded WebView |
| Painting quads as Verify does | A readable page needs hundreds of thousands of quads per frame |
| `create_image` per frame | Never freed: about 4 MB per 1280×800 frame |
| Patching noa-gpui to update textures | Outside the agreed dependency change. When noa-gpui can update an image, `ui/surface.rs` is the only file to change |
| Holding the CDP acknowledgement until the widget has drawn | Loses the final frame (0.2) |
| Keeping `Viewport::scale` and checking that it is 2 | Every place that builds a viewport could still get it wrong. Without the field no other scale can be asked for |
| A live view at 2× | Four times the pixels per frame to encode, send and decode. The frozen frame, on which people mark, is sharp |
| Telling a window's own size change by its content, a history of requests, or a tag that the host copies into the view | Views are coalesced, so content and tags of changes in between are lost |
| A custom size as a request with both sides | The side that the person did not touch overwrites what another window set |
| Naming a frame's page by `Page.frameNavigated` alone | A frame of the old page can follow it (0.2) |
| Naming it by the first paint without a new cast | The only frame of a page that stands still can come before that event, and no later one would carry the new number |
| Seeing a freeze, 中止 or a restart by the state in the view | Views and frames are coalesced, so a window can miss the state and see only what came after it |
| Taking the click count of the toolkit | It also counts presses that the page never got |
| The host keeps which buttons are down | A second owner of what the window's pointer state owns; it would keep a button whose release is never sent, as after a freeze |
| The window waits for the answer to each press, or takes back the right when the press is refused | Moves and the release are on their way before the answer comes, so a refused press would still give a drag. The host knows at once (1.8) |
| Asking AppKit which buttons are down (`NSEvent.pressedMouseButtons`) to find a release that never came | A second source beside the events, which names the state of now and not of the event at hand, and exists on macOS only. All it would bring back earlier is the hover (1.7, accepted limit) |
| The window holds a prompt back until its own marks are answered | The command line and other windows ask for prompts too. The host sees every request in one order (1.10) |
| Reading the highest ID back from the pictures in `shots/` | Annotations take IDs too and leave no picture |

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
- One session per worktree. Its **identity** (`paths::identity_of`) is the file root below, or the canonical path of the directory itself where there is none. It names the session, its socket, lock and state directory, and permits nothing.
- What `file:` may open is a second value, the **file root** (`paths::file_root_of`): the top of the worktree that Git names for the canonical directory. It is the output of `git -C <directory> rev-parse --show-toplevel`, made canonical, and it counts only when it is that directory or one above it. The call runs without the `GIT_*` variables it would inherit, as `git_path` in `crates/noa-widget/src/discovery.rs` does, because an inherited `GIT_DIR` makes Git name any directory a worktree. When Git fails, does not start or names another place, there is no file root. A `.git` entry by itself proves nothing: an empty one and a bare repository are no worktree (0.2). Outside a Git worktree there is no file root and the identity never stands in for it, so a session for `/`, or for a home directory that is no worktree, opens no file. The host takes both from `--repo` once, at its start.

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
| Host and guard together | Both pipe ends are closed, so Chrome exits by itself (0.2); in 1 of 39 trials one of its helper processes needed about a minute. The next host start deletes any profile whose lock is free |

`serve` takes an exclusive `flock` on the socket's path with the extension `lock` before it binds, as `Server::start_at` in `widgets/workflow/src/service.rs` does. The loser of a race exits 0 and both clients connect to the winner.

### 1.3 Chrome launch

Search order: `serve --browser=PATH`, `NOA_WEB_PREVIEW_BROWSER`, `browser` in `<state>/settings.json`, then Google Chrome, Chromium, Microsoft Edge, Brave Browser in `/Applications` and `~/Applications` (on Linux, the usual executable names on `PATH`). An override must be an absolute path to an executable regular file. A bad override is an error, never a silent fallback.

Flags: `--headless=new --remote-debugging-pipe --user-data-dir=<profile> --no-first-run --no-default-browser-check --disable-breakpad --disable-extensions --disable-component-extensions-with-background-pages --disable-background-networking --disable-renderer-backgrounding --disable-sync --hide-scrollbars --force-device-scale-factor=2 --mute-audio --use-mock-keychain --password-store=basic about:blank`. Chrome's own sandbox stays on: `--no-sandbox` is never passed.

**One device scale.** `Viewport::SCALE` is 2. The launch flag and `deviceScaleFactor` of every override are made from it, and nothing else carries a scale: `Viewport` has no `scale` field, `--viewport` takes a name or `WxH` as before, and a `scale` that a client sends is not read.

The environment is cleared and only `HOME`, `PATH`, `TMPDIR`, `LANG`, `LC_ALL` and `USER` are passed on, so API keys and `NOA_*` do not reach the browser.

### 1.4 Wire protocol

A message is `u32` JSON length, `u32` blob length (both big-endian), the JSON, the blob. The blob carries image bytes, so frames are not base64-encoded a second time. Limits: JSON 1 MiB from a client and 4 MiB from the host, blob 32 MiB. An oversized length is refused before anything is allocated.

- Client to host: `ClientMessage::Request { id, protocol_version, request }`, `ClientMessage::FrameTaken { seq }`.
- Host to client: `ServerMessage::Reply { id, result }`, `ServerMessage::Event(Event)`.
- A CLI call is one connection with one request. The widget keeps one connection, sends `Attach` first and then uses it for requests and events.
- Request IDs are per connection; replies may arrive out of order.
- `PROTOCOL_VERSION` stays 1 through the open units: no release has carried the protocol.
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
- Bound per widget: one encoded frame in the host; one encoded and at most three decoded frames in the widget. `Page.startScreencast` gets the width and height of the viewport as `maxWidth`/`maxHeight`, each at most 2560, and JPEG quality 80.
- The screencast runs only while a widget is attached, the page is not frozen and no change of the viewport is unanswered. A running cast ignores new bounds (0.2), so a change of the viewport stops it first, and it starts again with the size that the browser took, or with the last one when the browser refused.
- A cast ends only when the browser has confirmed its stop. When it refuses a stop or a start, or the request could not be sent, the host sends another stop 100 ms later and starts anew once that is confirmed. Until then frames are acknowledged and dropped, so none of an earlier cast counts for a new stretch (1.8). An answer to the start of an earlier cast, whatever it says, changes nothing about the present one.
- When a widget waits for a live picture and no cast runs for 10 s, because the browser refuses or does not answer a stop, a start or a change of the viewport, the view says `Failed` with the reason in place of `Loading` or `Loaded`. The host goes on trying, and the first frame or the answer to the present start takes the failure back.
  - *When the time ends.* A frame, a successful answer to the present start, and whatever makes no live picture due (a freeze that has begun, also while it starts over, a new document that is not shown yet, the last widget leaving) end it at once and not at the next tick, so a 中止 that follows in the same turn of the host has its whole 10 s. It begins anew with an `Open` and with a commit.
  - *Which reason is shown.* The refusal of the browser, as long as it refuses: that of a stop until a stop succeeds, that of a start until a start is answered with success. The refusal of a stop goes before that of a start. When the browser has said nothing for 5 s, half of the limit, both are forgotten and the reason is that the page does not respond. A start that is refused again and again keeps its own reason, also during the stops in between.
  - An `Open` meanwhile, 再試行 included, replaces the browser as after a crash, because a page that does not answer cannot be relied on to leave.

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
- Pointer moves keep only the newest position and wheel deltas under the same modifiers are summed until the next frame of the event loop; a turn under other modifiers starts another sum, sent after it. The newest position and each sum go in the order in which the last of each was made, so a drag does not overtake the turn before it, wherever it leads. Whatever the person does next (a press, a release, a key, leaving the area) and a lost capture send what waits first.
- What the person did before a key goes before whatever that key does, wherever the focus is and whether or not a widget uses the key or tells of it. `WebPreview` hands every `KeyDown`, `Text` and `Composition` to `Panel::before_input` (2.3) before the tree has it, and `Preview` answers with what waits. So a wheel turn and ⌘[ in one frame arrive in this order, one before ⌘L does not become part of one with ⌘ held, one before the left arrow in the address arrives at its own point, and one before the key that switches to annotating arrives before the `Freeze`.
- A request of the toolbar or of another panel that a press or assistive technology asks for goes after what waits, too.
- The end of a period sends nothing by itself: without a key or a press of this window before it, it drops what waits (row 18).
- What a widget tells while the window is laid out is handled in that frame. The toolkit tells a widget there that it lost the focus or the pointer (`UiTree::prepare`), so an area that is hidden loses its button only then, and the `Screen` of `noa-gpui-platform` 0.4.0 collects messages only after an input or an animation frame. `WebPreview` handles them after each layout and lays out again until none is left. So the release goes to the connection its press was made for, and no later input sends it.
- **In the order in which it was done, or not at all.** What the person did is never sent after something later that it would undo, whether the person did that or the host reported it. Views of other windows and answers to older requests change nothing about a request that was sent. The toolkit tells a widget that it lost the focus or the pointer only at its next event, frame or layout, so no request waits for the news that the focus went elsewhere. A custom size is sent when the person applies it (1.8), after what waits in the page area, as every request of the toolbar is.

- **A press goes to what the last frame showed at its place.** The window is laid out in a frame and at no other time, so whatever is heard between a frame and a press moves nothing away from under the pointer, and the press, what it decides about a composition (1.8) and the keys after it go to the same widget. The end of a load can bring the whole toolbar into one line, and the page then lies where a side of the size was.
- **A third click selects the text that is there now.** The toolkit looks up the pressed place in the text of the last frame, and a third click on a text that has become shorter since then reads behind its end and stops the program (`TextEditor::line_start` in `noa-gpui-core` 0.4.0). `WebPreview` counts the presses as the toolkit does. When a third click falls on a text field, a search field, a text area or a text view while a frame is due, it drops the layout of that text alone (`Widget::removed`), so the toolkit finds the start of the text. In a text of several lines it then selects the paragraph that the second click fell on. Until the frame, a move of the pointer changes nothing in the selection.

**Pointer state.** One value, `Pointer` in `ui/preview.rs` (2.3), owns everything the person began on the page area. `PageArea` and `Preview` share it, so nothing is copied between them.

*Every press and release of the window reaches it first*, by the way that keys take. The toolkit does not tell the area of a press that it spends on closing a menu or gives to another widget (`dismiss_overlays_outside` and the hit test in `noa-gpui-core-0.4.0/src/tree.rs`), yet the moves that follow can reach the area. `WebPreview` therefore hands each `PointerDown` and `PointerUp` to `Panel::before_input` before the tree has it, in its own `Screen::dispatch`. A press is *given* when the tree then delivers it to the area. Releases are handled here alone, wherever the tree delivers them. `ModifiersChanged` takes the same way and sends nothing: the tree tells the modifiers only to the widget that gets an event, and a release can go to the page that no widget gets.

A *period* is the time in which one picture on display takes one kind of input. In `Input` it is a live picture in browse mode, in `Marks` a frozen one while annotating, else `Nothing`. A period ends, also when the next one is of the same kind, at each of these:

| Ends a period | Next period |
|---|---|
| The view is frozen, by this or another window | `Nothing`, because the live picture is older than the frozen one |
| The view names another frozen picture than the one shown, also when no view of the end of the last freeze arrived | `Nothing` until that picture is shown |
| The view names another live stretch (1.8, J10): a freeze has ended or failed, 中止 was pressed, a browser was launched, the page shows another document, or the host gave up an input; in any window, and also when no view in between arrived | `Nothing` until the first picture of that stretch |
| Another picture: a frozen one, or the first live one of a stretch | by picture and mode |
| Another scale: the frame has other pixels, `css_width` or `css_height` than the one before | by the picture |
| Load `Failed` or `Blank`; phase `Starting`, `NoBrowser`, `Crashed` or `Closed` | `Nothing`; the picture is dropped |
| Connection lost, or a frame of a new connection | `Nothing` until its first picture |
| The mode changes | by picture and mode |

A load that ends by itself, a frame of the same stretch at the same scale, and a move or resize of the page area end nothing.

One `HostLink::poll` can bring several events, a loss and the next connection among them. The window shows each panel every event before it takes the next one, so what an event ends stays ended when a later event of the same poll brings the former state back. Nothing begun on the last connection reaches the next one, and nothing typed for it either. A freeze, a crash, a preset or a size of another window that came and went ends the same as when each view comes in a poll of its own. What a panel asks for by itself, the question about a pick once another panel has its answer (1.10) and the prompt for a new list, is decided once the last event of the poll was shown, so an event that ends it, or a loss, comes first. The frame of a page that is gone is dropped at its event and acknowledged after the last one, and only on the connection it came on.

Each button is *up* or down, and a button that is down has exactly one of three rights: *page* (the page got its press in this period, with the click count sent), *mark* (it began a mark in this period), *none*. "Inside" means on the page rectangle `P`. While the page area is hidden or not placed yet there is no inside, and a `Release` goes to the last point. "Last point" is the last CSS point sent in this period.

| # | Event | Condition | Sent or done | The button afterwards |
|---|---|---|---|---|
| 1 | Press of b, anywhere in the window | Before the tree has it | What waits. Then, when the release of b was never seen: when b had *page*, a `Release` at the last point; when it had *mark*, the mark is dropped and its outline goes | *none* |
| 2 | That press is given | `Input`, inside | `Press` with the count below | *page* |
| 3 | That press is given | `Marks`, inside, b is Left | A mark begins | *mark* |
| 4 | That press is given in any other case, or not given | | Nothing | stays *none* |
| 5 | Move | Some button has *page* | `Move`, clamped to `P`, with `held` = all buttons with *page* | unchanged |
| 6 | Move | Left has *mark* | The drag follows, clamped to `P` | unchanged |
| 7 | Move | Buttons are down, all *none* | Nothing: no hover and no question about an element | unchanged |
| 8 | Move | All up, inside | `Input`: `Move` with `held` empty. `Marks`: the point for the hover question. `Nothing`: nothing | |
| 9 | Move | All up, outside | Nothing; in `Marks` the hover outline ends | |
| 10 | Release of b, anywhere in the window | b has *page* | What waits, then `Release`, clamped to `P`, with the count of its press | up |
| 11 | Release of b | b has *mark* | What waits, then the element or the region is picked | up |
| 12 | Release of b | b has *none* or is up | What waits, and nothing for b | up |
| 13 | Capture lost | Directly after a release | Nothing; the area captures the pointer again when a button still has *page* or *mark* | unchanged |
| 14 | Capture lost | Otherwise (the area was hidden, another widget took the pointer) | What waits, then for each button with *page*, in the order of the presses, a `Release` at the last point; a mark is dropped | *none* |
| 15 | Wheel | `Input` | The turns made inside, whatever the buttons are | unchanged |
| 16 | Wheel | Else | Nothing | unchanged |
| 17 | The pointer leaves the area | | What waits; in `Marks` the hover outline ends | unchanged |
| 18 | A period ends | | Nothing is sent. What waits, the click series, the hover question, the drag and the composition are dropped | every button that is down stays down, with *none* |

- Rows 1 to 12 change only the button they name. A button with *none* therefore never yields a release, a drag or a hover, and it holds back no other button: with an old right button still down, a new left drag sends its moves with `held` = `[Left]`.
- **What the page holds.** `held` of `Move` and `Wheel` lists the buttons with *page* in the order of their presses, `held` of `Press` and `Release` those besides the one named. The host makes the arguments of `Input.dispatchMouseEvent` from the event alone: `buttons` is the bits of `held`, for a press with the bit of its button, and the `button` of a move is the last of `held`, else `none`. So a right click during a left drag gives `buttons` 1, 3, 1, 1.
- **Row 14 waits for nothing.** The toolkit reports the loss of a hidden area while it lays the window out, and `WebPreview` handles what the area tells in that frame, as said above for every widget. So the `Release` is sent in the frame in which the page goes out of sight, before any end of its period that reaches the window later. A page or a connection that is gone before that frame gets none.
- Row 13 is needed because the tree ends a capture at every release (`PointerUp` in `tree.rs`) and reports the loss within the same dispatch, so the loss that directly follows a release is that one.
- **Click count.** `Pointer` counts by itself. A press that the page gets continues the series when the press before it, anywhere in the window, was one that the page got in this period, of the same button, and at most `UiTree::multi_click` away in time and in place; then the count is one more than that one's. Else it is 1. So a press on a menu, in the margin or on another widget breaks the series: presses at 14, at 20 to close a menu and at 17, each 0.1 s after the last, count 1, nothing, 1.
- **Focus.** The tree gives the area the focus at every press that is given. When a period begins or ends, the area gives up the focus it holds, so keys reach a page only after a press or a Tab on the picture now shown. The one exception is a change of the number of the live stretch alone (1.8). The IME is on only in `Input`, at the last press the page got. The comment field keeps its focus and its text.
- **Accepted limit.** The toolkit drops a release while it has no pointer position (`translate` in `noa-gpui-platform-0.4.0/src/input.rs`). That is so when a button is let go outside the window after the pointer has left it and before it has moved again. To the widget this is the same as a button that is still held, so the button stays down until it is pressed and released again in the window:
  - Within the period it keeps *page*, and its next press sends the missing `Release` first (row 1).
  - The end of the period takes only its right (row 18). The page gets no `Release` for it any more, neither then nor at its next press.
  - After that it holds back the hover (row 7) and nothing else: presses, drags, wheel turns and keys go on, with the other buttons too. The first move after its next release hovers again.
  - A release that the window does see, for example while the page is frozen, makes the button up at once (row 12), so the first move in the next period hovers.

The table was walked as a program behind a copy of the toolkit's capture, with presses that are given, spent on a menu or taken by another widget, against the rules in its bullets, read off the log of events alone: every sequence of up to 5 of 22 events with two buttons, and 4,000 random ones of up to 60 events with three. They agree. With a hover during a press that was not given, or with the toolkit's click count, they differ. A second program puts a window behind an outbox that keeps only the newest view and the newest frame: in 60,000 random orders of freeze, end of a freeze, 中止, crash, launch and delivery no right outlived an end that the window had been told of, and input always came back. A third one puts inputs on their way to a host that refuses some of them (a freeze that is waiting, 256 open requests, a wait that was too long): in 100,000 random orders Chrome got no drag and no release without its press. It does without the comparison of numbers, without the end of the stretch at an input given up, and when a freeze fails without a new number.

Keyboard, while the page area has the focus:

| noa-gpui event | CDP |
|---|---|
| `KeyDown` of a named key other than Space | `Input.dispatchKeyEvent` `rawKeyDown` or `keyDown`, then `keyUp` |
| `KeyDown` of Space or a character | Not sent: `Text` follows for the same press. With Ctrl no `Text` follows, so it is sent like a named key |
| `Text` of one ASCII character, a space included | `keyDown` with `text`, then `keyUp`, so the page sees key events |
| Any other `Text` (a committed IME text, a paste) | `Input.insertText` |
| `Composition` | Not sent. The uncommitted text shows in a line under the page, as long as the page area has the focus |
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

`Load` is `Blank`, `Loading`, `Loaded` or `Failed { reason }`. `SessionView::url` is the last main-frame address that `policy::check` allowed, also when its load failed or the page has left it for another scheme (1.11). `Restart` and 再試行 return to it, `Restart` with the last viewport. The page of an `Open` that a newer one replaced may still arrive and never counts as the page of the newer one; while 4,096 such pages are outstanding, `Open` is refused with `unavailable`. Chrome answers a replaced `Page.navigate` with `net::ERR_ABORTED`, and such a page is not outstanding. Back and forward go to the nearest history entry that `policy::check` allows, and `can_go_back` and `can_go_forward` say whether there is one.

**Size.** `SetViewport` names a preset as a whole. A custom size goes through `Resize { width, height }`, which carries only the sides that the person applied; `Resize` with neither makes the present size a custom one. The host fills in the missing side from the size it last asked of the browser, which can be newer than the one in the view, or from the view when no browser runs. So a width and a height that are applied one after the other before any answer both count, and the side that nobody applied here stays as another window set it. The merged size passes `Viewport::custom`. Both requests are answered once the browser has answered, with the session or with the error, so a window that has the answer has a view that is at least as new as its change. `Viewport::custom` is set for every size that is not a preset, so 1280×800 as a custom size is not the desktop preset, and every window shows what the session says.

**The two fields.** Width and height are two plain text fields, and a button 適用 stands behind them. A side shows one of three things:

| A side shows | From | Until |
|---|---|---|
| What is *typed* | The first change that the person makes to its text. A composition is such a change, also one that is given up | It is applied or given up |
| What was *applied* | The person has applied it, and it held a number | `resized` is not `Open` any more (2.3), the person changes the text, or the typing is given up |
| The session | Else | |

- While a side is typed, nothing that arrives touches its text, its selection, its composition or its undo history: no answer, no refusal, no view and no other window. The focus plays no part in this. What is typed stays wherever the focus goes, and 適用 stays enabled.
- **A composition that is open when its side is left** becomes part of the text, as if the input method had committed it, so 適用 sends what the field shows. The toolkit drops a composition when its field loses the focus (`Editable::event` in `noa-gpui-core` 0.4.0), and it tells nothing before. So `WebPreview` enters the composition as a text before it hands on a press that falls outside the field, and ⌘Z then takes it back as it does any other text. Assistive technology moves the focus without an event; the composition is then put into the text by 適用 or by the next frame. A press on the field itself leaves the composition open, and keys belong to the input method.
- **Applied** by 適用 or by Return in either field. One `Resize` carries exactly the typed sides, as the fields show them at that moment, limited to the range of `Viewport::custom`, also when a length is the one of the session. A typed side that holds no number is not sent and shows the session. When no side is typed, 適用 is disabled and Return sends nothing.
- **Given up** by Escape in either field, by a choice of the person on 画面サイズ, and when the fields are hidden or disabled: another window chose a preset, the page is frozen or gone, also by a load that is `Failed` or `Blank`, or the connection is lost. Nothing is sent. Both sides show the session, also one that was applied and is not answered yet, and after a loss the last session that was heard of. A key during a composition belongs to the input method, so Escape then ends the composition alone. The toolkit tells nothing of a press on the segment that is chosen already, so such a press is no choice.
- Return and Escape are the only keys that do something to a length. The others move the caret, edit the text or go on to the window, as in any text field.
- When two windows apply the same side, the one that reaches the host last wins. A typed side is sent also when another window has set it in the meantime: the person said so.
- When the text of a side that is not typed is replaced and was selected as a whole, the new one is too, so that the digits typed next replace it.

**Live stretch** (J10). `SessionView::live` is the number of the present stretch of live pictures. It rises

- when a browser is launched;
- when a freeze ends, and also when one fails;
- when a `History` request with `Stop` (中止) arrives, also when it is refused because 256 requests are open;
- when the main frame commits another document; a move within a document does not count;
- when the host gives up an `Input` of the present stretch before it went to Chrome, for another reason than a freeze: 256 requests are open, its time ran out while it waited behind another request, the page is leaving for another address, or the queue to the browser took it not at all or only in part.

`FrameMeta::live` is the stretch that the frame belongs to. A live picture takes input only while its number is the view's. A window that never saw the freeze, the crash or the 中止 in between, because views and frames are coalesced, still sees a higher number, so nothing begun before it goes on.

**An input names its stretch.** `Request::Input` carries the number of the picture it was made on. The host compares it when it hands the event to Chrome, not when it arrives, and answers another number with `conflict`. From the arrival of `Freeze` to the end of the freeze it refuses every input anyway, and so it does while no browser runs, until the launch that raises the number. So within one stretch nothing follows an input that was refused: when the page did not get a press, it gets neither its drag nor its release, whether or not the window knows yet. For example, A asks for a freeze that waits, B presses and is refused, the freeze fails: B's moves and its release carry the old number and are refused too, and B's next view ends the period. The window therefore keeps no request numbers of its presses, and the click series ends with the period. An event that Chrome has been handed counts as received, whatever Chrome answers. A click of the command line ends at the first of its events that could not be sent.

A refusal is shown when the input was a press, a key or a text (`Action::is_deliberate`, J5). Refused moves, wheel turns and releases say nothing, because the end they come from shows by itself. A refused question about the element under the pointer says nothing either: no outline appears, and adding the mark looks the element up again and says why it cannot. No `Inspect` is deliberate, so none clears the reason of another refusal, the selector that a person enters in the debug panel included. The refusal of a selector is shown, and the next selector takes that reason away again, but never the reason of another request, also when both have the same words.

Each rise comes with a new cast, so that a picture of the new stretch follows also from a page that stands still (0.2). After a launch, and after a freeze that had begun to take its picture, the cast starts anyway. For a document the host stops it and starts it again when the new document is shown (first paint, end of loading, or the commit of a restored page), in every other case at once. From the rise until the browser has confirmed the stop (1.5), frames are dropped; those after it carry the new number.

When nothing but the number has changed for a window, the scale of the picture included, the area keeps its focus, so that a person can type on in the page that a Return or a click has opened; what is typed before the first picture of the stretch is not sent.

**Target** (J17). `SessionView::target` is the number of what the windows show. The host raises it, and publishes, when something else takes that place:

- at every rise of `live`, and at every freeze;
- when an `Open` is accepted, also while no browser runs; a refused one raises nothing;
- when the main frame goes to another document. The commit of one, an error page included, raises `live`. Every report that a load of the main frame has ended without a commit, as a download does, raises the number too: `Network.loadingFailed` of any document request of the main frame that has not committed, whoever asked for it, and the answer to the newest `Page.navigate` that says so with `isDownload`, with an `errorText` or with an error of the protocol. The host remembers the newest 4,096 document requests that have neither committed nor failed, and does not ask which `Open` one belongs to. So one failed load can raise the number twice, and the late end of a load that a newer `Open` has replaced raises it once more. A request or a held click made between two such reports is refused, and the person presses again;
- when a move within the document brings the page back that a failed load had left in place behind its card;
- when the address on show reads like one that was on show under the present number and is another, because the two differ only in what 1.11 hides or cuts off. It does not matter whether a move within the document or a late commit brought it, nor what was on show between the two. The host remembers 256 addresses of one number, all but what is shown as a digest, and one more raises it too. While the page is frozen this raises nothing: no `Open` is carried out then, and the end of the freeze raises the number.

Any other move within a document, a title, a reason, a size, a load state and a frame of the page raise nothing. Neither does the crash of a page that is not frozen; the launch after it does. The number never goes back while the host lives, also not over a restart of the browser. It says nothing about the address: two addresses that differ only in what 1.11 hides read the same, and only the number tells them apart.

**Where both numbers start.** `live` and `target` of a host start at its start time in milliseconds, like the IDs of pictures and annotations (below), and rise by one from there. A window connects by itself to the next host of its worktree, and what it had queued for the page of the last one goes there too. A host raises its numbers far less often than once in a millisecond, so the next one starts above them, and the old numbers name nothing there: the input and the aimed request get `conflict`, and nothing reaches the new browser. A number is only ever compared for being the same, and none has a meaning of its own, 0 included. **Accepted limit:** neither number is written to a file, so a clock that is set back between two hosts, to a moment that falls among the numbers of the earlier one, can make them equal.

**A request names what it was aimed at.** `Request::At` carries the number of the view that the person saw, and the request itself. The host compares the number before it does anything, an `Open` inside must also name the address on show, because a move within the document may have changed it, and an `Unfreeze` inside must find a picture on show, so it ends no freeze that is still under way. Else it answers `conflict`: ページが別のものに替わった, and nothing reaches the browser. With the present number the request inside is carried out as if it had come alone, but for an `Open`: under the number it opens the address behind the one on show, with what 1.11 hides, and alone it opens the address as it was entered, also when that reads like the one on show. Whatever sorts requests (what is deliberate, what may change the session, what a freeze refuses) judges the one inside.

| Request | Sent with the number |
|---|---|
| 再試行, 再起動 and 再読み込み on the card and in the toolbar, ⌘R, 再開, the click that ends annotating, Return in an address that nobody edited | Yes |
| The click that ends annotating while the window's own `Freeze` is not answered | Yes, once the answer has named it, see below |
| 戻る and 進む, because two quick clicks are two steps; 中止, because a redirect must not make it fail; an address that a person typed; 適用 | No |
| Every request of the command line | No: it means the page of that moment |

An address counts as edited from the first change until it is sent or the address of the session takes its place in the field. That address takes the place of an edited one only when it changes while the field does not have the focus. A sent one gives its place to it as soon as the target is another one than when it was sent, also when both read the same, unless the host has refused it (`UiState::opened`) or the person has changed it since. So Return then goes to what the windows show and not to the address that was sent. A refused one counts as edited again: it stays in the field, also when another window opens another address, and Return sends it again.

**A held click does what its button offered, or nothing.** The press keeps the action that the button offered, its number included, and for 再試行 without a browser also the path in the field. The release does exactly that action. Once the button offers another one, or none, the click is void, also when the first offer is back at the release and whatever keys or other buttons are pressed meanwhile. So a press on 再読み込み never becomes 中止, nor the other way round. Another reason, title, size or load state with the same offer leaves the click in force. A key acts on what was drawn when it was pressed, by the same rule; a path that the person has just typed counts as drawn. 戻る on the card carries no number to the host, but its click is void once the number has changed. 戻る and 進む in the toolbar act at the release.

One change of the number leaves a held click in force: the first picture of a freeze that this window asked for, under a click on the selected 注釈. The click then ends that freeze under the number of the view that shows it.

**The answer to a freeze names it.** Two windows can ask for a freeze at the same time, and the host refuses the later one. No view says whose picture it shows. So the host answers `Freeze` with `Session`, the view that this freeze made, and its `target` is the number of the freeze. Until then the selected 注釈 offers to give the freeze up, whatever the views show meanwhile, and no view voids a click on it.

| The window's own `Freeze` | Annotating goes on | The freeze was given up |
|---|---|---|
| Not answered | The mode stays, whatever the views show | The window browses, says 注釈の取り消しを待っています and sends nothing. The page takes no input until the freeze is answered: it waits for 10 s at most (below), and its picture may take as long again. Another click on 注釈 takes the freeze up again and asks for no second one |
| Done, and the newest view has its number | The window annotates. When a later view shows the freeze of another window, and none without a picture came between, it goes on with that picture: a click that is held on 注釈 is void, and a new one names the picture that it was made on | The window sends `Unfreeze` with that number, and says nothing when the host refuses it |
| Done, and the newest view has another number | The freeze has ended already. The window browses and sends nothing, so the freeze of another window stays | Nothing is sent |
| Refused | The window browses and shows the reason | Nothing is said |

再開 is what ends the freeze of another window on purpose. A window that closes before the answer to its freeze, given up or not, leaves the page frozen as one that closes while it annotates does; 再開 in another window goes on (1.12).

**Accepted limit.** The host compares with what the browser has reported. A document that the page itself opens in the moment in which the request arrives is not known yet.

Console, network and annotations live in the host in bounded rings with a rising `seq`. The widget asks for what follows the last `seq` it has. `frozen` is set from `Freeze` until `Unfreeze`; a crash, `Restart` and the last widget detaching clear it too. Annotations survive `Unfreeze` and reloads, because each belongs to its own stored frame.

While the page is frozen, no client can change it, so an annotation describes the element in the picture:

- The host answers `Attach`, `Status`, `Console`, `Network`, `Inspect`, `Screenshot` of the viewport, `Restart`, `Close`, `Unfreeze` and the `Feedback…` requests. Every other request, `Evaluate` and a full-page `Screenshot` included, is refused with `conflict` before anything goes to Chrome. The `Screenshot` of the viewport is the frozen picture itself.
- A mark names its picture. `FeedbackAdd` carries the `FrozenFrame::id` of the picture that was on display when the person pressed, taken from its `FrameMeta::frozen` and not from the newest `SessionView`. When the page is not frozen, or frozen as another picture, the host answers `conflict` before it looks up an element or stores anything, so a late mark cannot land on a picture frozen since by another widget. Pictures, annotations and screenshots take their IDs from one counter. It starts at the host's start time in milliseconds, or at the number in `<state>/<key>/last-id` when that is higher, and every ID is written to that file before it is given out. So neither `Restart` nor a new host uses one again, whatever the clock says and whether or not the ID has left a picture. When the file cannot be written, the request fails with `storage` and gives out nothing; when it holds no number, the host does not start and names the file.
- The refusal begins when `Freeze` arrives. `Freeze` itself goes on once Chrome has answered every request of the refused kinds that was sent before it, a timed-out evaluation included. After 10 s without that answer it fails with `conflict` and the page stays live.

### 1.9 Debugging data

- Console: `Runtime.consoleAPICalled`, `Runtime.exceptionThrown`, `Log.entryAdded`. The source is the top stack frame, one-based.
- Network: `requestWillBeSent`, `responseReceived`, `loadingFinished`, `loadingFailed` joined by request ID; a redirect closes one entry and opens the next. The `ExtraInfo` events, which carry the raw cookies, are not consumed. Bodies are never fetched.
- Iframes in another process are attached as child sessions, at any depth: `Target.setAutoAttach` is set on the browser, on the page's session and on every child session (0.2). So their console and network entries are listed too.
- Inspection: `DOM.getNodeForLocation` or `DOM.querySelector`, then `DOM.getBoxModel`, `CSS.getComputedStyleForNode` reduced to `STYLE_PROPERTIES`, and `DOM.getOuterHTML`. The selector is the shortest of: a unique `#id`, a unique `[data-testid]`, a path of `tag:nth-of-type` from the nearest unique ancestor. It is checked with `querySelectorAll`.

### 1.10 Feedback and sending

1. **注釈モード** sends `Freeze`: the host waits for earlier changes to the page (1.8), stops the screencast, holds the page still, takes a PNG at the viewport's scale and stores it. Hit tests therefore run against the DOM that the picture shows.
   - A document that has just arrived is shown first: the hold waits for its first paint or the end of its loading, for a frame at most 2 s after it arrived, for the page itself until the freeze fails after 10 s (0.2).
   - Holding: `Page.waitForDebugger` stops the scripts of the page and of each frame of another process. When the page refuses it, or a frame of the page's own process cannot be held, the freeze fails with the reason and everything goes on. Then, in every frame, each running animation gets `playbackRate` 0 and each `svg` element is paused, in shadow trees too. Closed shadow trees and `marquee` are found with `DOM.getFlattenedDocument`. Only when all of them are held is the picture taken, a second time when an animation was held (0.2), and again until no scroll position of any frame or shadow tree changed while it was taken.
   - A frame keeps the document that the picture shows: the answer to its next one is withheld, and a frame of another process that becomes ready meanwhile, or attaches once the picture is taken, is not resumed (0.2). When a frame shows another document or moves to another process while the picture is taken, everything goes on until that document is shown, and is then held again. When one does so later, which only a document from a service worker, `data:` or `blob:` can, the freeze ends with a notice.
   - A point inside a frame of another process is looked up in the session of that frame, at any depth. Its box is given in CSS px of the page and its selector as `frame >>> element`, as for other frames.
   - `Unfreeze`, and whatever else ends a freeze, continues what was withheld, gives back exactly what was held and lets the scripts go on, in this order (0.2). What the page itself had paused stays paused.
   - **Accepted limit.** Videos, animated images and what a worker draws on a canvas go on. They move no element, and the picture and every `Screenshot` of the viewport show the same moment of them. In a page of more than about 33,000 elements, or with more than 16 Mi characters in its attributes, animations and scrolling inside closed shadow trees and `marquee` go on too. A frame of another process that does not answer for 2 s, for example because its own next document is late, that shows nothing of its new document within 2 s, or that refuses to be stopped is not held; it is picked as a whole, and its box stays right. A frame that sets out for another document within a few ms of the freeze and gets its answer only after the end of the freeze may stay unfinished until it is loaded again (0.2).
2. A click picks an element, a drag of more than 4 points a region, each on the picture shown at the press (1.8). Each gets a comment and can be edited or deleted.
   - **One outline at a time.** While a mark is being written, that is from the pick to its addition or 取消, only that mark is outlined, and the pointer asks nothing. A click or a drag picks anew and replaces it. Without such a mark the hovered element is outlined.
   - An element is outlined only from the answer to the window's own newest question, at the point that this question named, in the present period (1.7). The window keeps that point and the number of its question, and reads the answer from `UiState::inspected` (2.3). A number that it did not ask for is the question of another panel. When that one is answered or refused, the window asks its own again if a pick still lacks its outline and nothing else that came with the answer has ended its period or its freeze (1.7). Until the answer comes nothing is outlined. What is pressed or typed in another panel plays no part.
   - The hovered point is read off the place of the pointer in the window and the place of the page there. Once the area has been told of the pointer in the present period, by a move over it or by a press or a release anywhere in the window, the toolkit is asked for that place after each layout, wherever the pointer was left: beside the page after a drag, on the comment or on 取消. When the page is placed anew under a still pointer, the old outline goes at once, and the element that is now under the pointer is asked about. A release, of any button, leaves the pointer over what lies there.
   - **While a button is down** nothing is hovered (1.7, row 7), also when the pointer stays where it was: the outline goes at the press, and neither a move from just before it nor a page that is placed anew asks anything. When the last button is up, the point that is then under the pointer counts: its answer outlines the element at once, or it is asked about.
   - **Out of sight and back.** Hiding the page, with its pane or under something else, takes the outline away and changes nothing else. The page is under something else whenever its layer is hidden for it (1.6), so also when a menu meets another part of the page than the one under the pointer. Presses, drags and wheel turns do not depend on this. When the page is back in the same period, no event of the pointer is needed: at the point that the last question named, its answer outlines the element at once and nothing is asked; another point, or one whose question was refused, is asked about. Only a new period and the pointer leaving the window end this. The toolkit names no place for a pointer outside the window, and it hovers nothing once the hovered widget was hidden, so it would not tell of the leaving. The window therefore gives it the place of the pointer again when the page is back under it.
   - The outline is drawn in front of the listed annotations and their numbers, so nothing that is already marked hides what is being marked.
   - The point of the outline is the point that `FeedbackAdd` sends.
   - A region lies inside the picture. The dark line of an outline keeps its own width away from the edges of the picture (`feedback/annotate.rs`), so a region reaches at least one pixel further in than that, and its line shows on a white page too. One function makes it from the two ends of the drag, and its result is both drawn and sent. The outline of an element that is thinner than that along an edge is drawn wider in the same way. While a region is being dragged, Return adds nothing.
3. `FeedbackPrompt` makes the prompt and one annotated PNG per frozen frame, once every mark that was asked for before it is stored or refused (below). The person reads and edits it in a text area.
4. **送信** or **コピー**. Nothing is sent without this press.

Send steps, in order; the first refusal ends it with its reason and leaves the prompt as it is:

1. Connect with scopes `read, control, input`, as `IpcConnect::connect` in `widgets/verify/src/live/ipc.rs` does, including its minimum version for `refuse_shell`.
2. The server instance (`Client::server_instance_id`) is the one the pane was chosen from.
3. The pane exists, has not exited, and holds `claude`, `codex` or `agy`.
4. The agent reports that it is ready: `input` without `blocked`, or `finished` (the rule of `Pane::reports_ready`). An agent that has reported nothing yet is not ready. Only the state that the pane reports counts, not whether the agent has had a first turn: `report` in `scripts/noa-agent-hook.py` gives `input` for Claude Code's `idle_prompt` notification and `finished` for `Stop`.
5. The input line on the screen is empty. The tail of the screen is read with `noa.getGrid`, whose spans keep their attributes (`Attr::Faint` in `crates/noa-ipc/src/protocol.rs`). `noa_ipc::Client` has no method for it, so it goes over a second read-only connection with tungstenite, as `server_version` in `widgets/verify/src/live/ipc.rs` does. A row that holds `[Pasted` or `[Image` after the prompt sign is a pasted block and so a draft, faint or not; this is looked at first. Any other text that is entirely faint is a placeholder and counts as empty, and what is left is a draft. An input line that is not found or cannot be read is refused too. Which rows make an input line is a table per agent (below).
6. Paste through `Client::send_text_with` with `require_paste_mode` and `refuse_shell`.
7. Wait 150 ms (`SUBMIT_DELAY` in `widgets/repo-browser/src/live.rs`), then read the panes again. Go on only if the pane has not exited, holds the same agent as in step 3, and that agent still passes step 4, so it is neither blocked nor asking permission. `send_steps` in `crates/noa-app/src/ctl.rs` makes its recheck, `awaits_answer`, at the same point.
8. Send `\r` with `refuse_shell`, not as a paste.

Only these screens hold an input line, read from the last row that is not blank upwards. Everything else, a permission question and a menu included, is refused as unreadable.

| Agent | Rows, from top to bottom |
|---|---|
| Claude Code | A blank row; an edge (a row of `─`); one row that starts with `❯`; an equal edge; any number of rows of the person's own status line; the mode row. The two edges are the last two on the screen, and nothing but the row between them decides between empty and draft. More than one row between them is refused as unreadable, as merged. The text of the status line is not read, also when it holds `[Pasted` or `❯`. An edge above the box that is followed at once by a row with a prompt sign, or that touches the box, leaves the screen unreadable, as merged |
| Claude Code, its mode row | Two spaces, then one of: `-- NAME --` with anything after it; `? for shortcuts`; a text that ends in `(shift+tab to cycle)`. A `NAME` other than `INSERT` is refused with its own reason, because vim's other modes take a paste as commands |
| Claude Code, short window | The edge and the row with `❯` at the end of the screen, only with a faint placeholder, as merged |
| Codex | A blank row; one row that starts with `›`; a blank row; the model row `  MODEL EFFORT · NAME · Context N% left`, which may go on with ` · ` and the name of the thread in any text; the keys row `  ← for agents · ? for shortcuts`, which may go on after at least two spaces with a warning in any text |
| agy | As merged |

**Accepted limit.** Only empty input lines were seen on real panes, and in Claude Code only with `-- INSERT --`. A Claude Code whose mode row names no vim mode counts as one without vim.

If step 7 fails, or Noa refuses the Enter, the message says that the prompt is in the input line and was not submitted. If Noa answers a write with `OutcomeUnknown`, or the connection ends during it, the message says that the text may have reached the pane, and no write follows: a paste with an unknown outcome gets no Enter. In no case is anything sent again.

**Accepted limit.** Input or a state change that arrives between the last check and the write it guards is not detected. The input line is read once, in step 5, and shows only what the agent has drawn; the agent's state is last read in step 7. The widgets Noa ships today have the same limit: `answer` in `widgets/workflow/src/adapters/ipc.rs` checks the reported state and then writes. This is a decision, not an open defect. No unit changes Noa's core for it.

**A prompt comes after the marks before it.** The host stores a region at once, but looks an element up first, and it goes on with other requests meanwhile. A `FeedbackPrompt` therefore waits until every lookup for a mark that arrived before it has ended, with a mark or with a refusal, and is composed from what is stored then. Whether there is any annotation at all is asked only then too. A lookup ends within 10 s of its start and starts within 10 s or is refused, so the prompt waits less than the 30 s of the command line. Marks that arrive after the prompt do not hold it back. When the session ends first, the prompt is refused like every other open request.

A prompt names the state it was made from: `PromptDraft::revision` is the `Feedback::revision` that the host composed. The window keeps a prompt while the newest revision it knows is not higher, so the late notice of an edit or an addition that the prompt already holds changes nothing. It knows a revision from a notice, a list and a prompt. The answer to a change of its own names none, and the revision of a prompt does not tell whether it holds that change, because another window may have raised it. So the order of the requests decides: a prompt holds every change that was asked for before it. Once an addition, an edit or a deletion is answered as stored, a prompt asked for before it can be neither copied nor sent, whatever its revision and also while the notice is still on the way, and it is asked for again. A prompt that arrives with a lower revision than the newest one known is asked for once more; when that one is outdated too, the panel says 注釈が再び変更されました. A refusal names no revision, so when the revision has risen since the request, the prompt is asked for again.

While a prompt is on its way, a new list asks for no second one: the prompt may already hold what the list shows. Nor does a list ask for one while the message or another refusal stands; the next change takes that away, and its list asks again. A change that the person makes in this window starts the count anew when it is stored, so marks added one after the other never end in the message. A refused change and the changes of another window leave the count. When the second prompt is outdated too while a change of this window has no answer yet, the window waits for that answer: a stored change asks for the prompt again, and the message comes when all of them are refused.

**A mark is known by its answer** (`UiState::added`). When it is stored, the comment is cleared and its outline ends, unless the person has begun the next mark: a comment that was changed since, a composition in it included, stays, and so does a new pick. When it is refused, or the connection is lost, the comment stays, and so does the outline as long as its picture does. The answer to an earlier mark changes nothing but the notice.

Prompt text: instructions and comments are the person's words, outside any fence. Page-derived text (URL, title, selector, HTML, styles) is inside a fence labelled as untrusted page data. The fence is longer than the longest run of backticks inside it, so the content cannot close it. Control characters other than newline and tab, bidirectional controls and zero-width characters are removed; every field has a length limit and a visible mark where it was cut.

Over `MAX_PROMPT_BYTES`, HTML is shortened first, then styles. Comments are never shortened. When the rest alone is over the limit, `compose` returns `too_large` with the number of bytes over it, and there is no prompt: 送信 and コピー stay disabled with that reason until the person shortens or deletes annotations, which makes the prompt again. An edit of the prompt that goes over the limit disables 送信 only.

### 1.11 Trust boundaries

| Boundary | Rule |
|---|---|
| Page → host | CDP strings are data: bounded, never used as a path or a command. File names come from counters |
| Address → page | An address that a person or an agent enters is `http`, `https`, or `file` inside the file root (1.1). `policy::normalize` refuses everything else before anything goes to Chrome |
| Page → files | No `file:` URL outside the file root loads, and none at all without a file root. `Fetch.enable` on `file://*`, set on the page's session and on every child session before it is resumed, applies `policy::check` to every `file:` document and subresource, whoever asked for it |
| Page → its own content | `data:`, `blob:`, `about:blank` and `srcdoc` read no local file. In subresources and child frames they work as in a normal browser: the host neither refuses nor changes them |
| Page → its main frame | A page may move its main frame to another scheme, and that may commit. When `Page.frameNavigated` of the main frame names a URL that `policy::check` refuses, the host navigates to `about:blank`, sets `Load::Failed` with a reason that names the scheme, and notes it in the console. The reason stays until the next navigation. `about:blank` itself and a failed load (`unreachableUrl`, 0.2) are left as they are |
| Page → person | Popups are closed and listed in the console with their URL. JavaScript dialogs are dismissed and listed. Downloads are denied |
| Page → agent | CLI output puts page-derived values under `"page"`; the skill and the prompt say that it is untrusted |
| Secrets | `redact` replaces the values of `Authorization`, `Proxy-Authorization`, `Cookie`, `Set-Cookie`, and any header whose name contains `token`, `secret`, `api-key`, `apikey`, `password`, `session` or `csrf`, before an entry is stored. URLs lose user info and the values of query parameters with such names. HTML excerpts lose the `value` of password and hidden inputs. What a page logs or throws is judged per argument as the browser sent it, and only then turned into text (below) |
| Other users | Socket 0600 in a 0700 directory, peer user check, state directory 0700, files 0600, no TCP port |
| Same user | Trusted, as in `docs/BOT.md`: `evaluate` runs any script in the page and can read what the page can read |

**Secrets in the console.** An argument is a `RemoteObject` of the protocol. The judgement reads every string in it at every depth: `value`, `unserializableValue`, `description`, `className`, and in `preview` the names, values and `valuePreview` of `properties`, the keys and values of `entries`, and their descriptions. It leaves out only what the protocol itself words (`type`, `subtype`, `objectId`, `overflow`). It never reads the shortened text made for display.

- The names are `authorization`, `cookie`, `token`, `secret`, `api-key`, `apikey`, `password`, `session` and `csrf`, in any case, also inside a longer name, with `_` and a space read as `-`.
- An argument is hidden when it holds one of them and is structured. An object or a function (`type` `object` or `function`) always is. Another argument is when its text holds any of `:` `=` `[` `{` `"` `'` or a line break. A fixed text takes the place of the whole argument, calls it possibly secret and gives the name.
- **Names on their own.** When a string argument, without the spaces around it and without one `:` or `=` at its end, is exactly `Authorization`, `Proxy-Authorization`, `Cookie` or `Set-Cookie` in any case, the argument after it is hidden too, and only that one. The fixed text gives the word of the hidden argument itself, or, when it holds none, the name before it. An argument that is hidden for this reason and is such a name again hides the next one in the same way. This list is final. `sessionCount:`, `tokenCount=`, `Session expired:` and `Authorization: Basic Zg==` hide nothing after them.
- Apart from that, each argument is judged by itself, also one that follows a hidden one. Well-known messages that merely hold a name, such as `Unexpected token`, are taken out before the judgement, as `WELL_KNOWN_PHRASES` has them. Thrown values are judged in the same way.
- This hides too much at times. **Accepted limit:** a secret logged without such a name, or in a text without any of these characters, cannot be recognised and is stored as it is.

### 1.12 Failures

| Failure | Shown | Way on |
|---|---|---|
| No browser | ブラウザが見つかりません, with the paths searched | A path field and 再試行 |
| Chrome does not start, or exits | The exit status and the last line of its stderr | 再起動 |
| Page crash | ページがクラッシュしました | 再読み込み |
| The browser gives no live picture for 10 s (1.5) | ページが応答しないため、画像を受け取れませんでした, or the refusal of the browser while it refuses | 再試行 opens the address in a new browser; the page comes back by itself when the browser answers |
| Page frozen by another window | ページは注釈のために止まっています | 再開 in place of 注釈, also after that window has gone. A held click follows the rule of 1.8, so it neither freezes a page nor ends another freeze. Neither does a second click on 注釈 when both windows asked at the same time |
| What the person aimed at was replaced meanwhile (1.8) | When the window knows it: nothing, the new page or card is there. When only the host knows it: その間にページが別のものに替わったため、この操作は実行しませんでした | The same button again, on what is then shown |
| A mark that the host refused | The host's reason; the comment is kept | 追加 again |
| Load failure | The `errorText` of `Page.navigate` or `Network.loadingFailed`, with a Japanese explanation for the common ones | 再試行 |
| Refused URL | Which rule refused it; without a file root, that `file:` needs a Git worktree | The address field keeps the text |
| The page moved its main frame to another scheme (1.11) | ページが表示できない種類のアドレスへ移動しました, with the scheme | 再試行 opens the last address; 戻る |
| Host not reachable | 接続が切れました | Reconnects once by itself, then 再接続 |
| Evaluation or screenshot takes over 10 s | `timeout`; `outcome_unknown` where the page may have changed | |
| Noa server off | Only sending is disabled, with the setting to change; copying works | |
| The agent is not ready (1.10) | Its state; nothing was pasted | 送信 again once it is ready, or コピー |
| The input line holds a draft, or cannot be read (1.10) | 入力欄に下書きがあります or 入力欄が空か確かめられません; nothing was pasted | The person looks at the pane, then 送信 again; or コピー |
| A press, a key or a text did not reach the page (1.8) | The host's reason | Again, on the picture then shown |
| The picture changed before a mark was added | 画面が変わりました; the comment typed so far is kept | Pick again on the picture now shown |
| The recheck before the Enter fails, or Noa refuses the Enter | プロンプトは入力欄にありますが、送信していません | The person finishes in the pane |
| Prompt over its limit | How many bytes it is over; 送信 and コピー are disabled | Shorten or delete comments; the prompt is made again |

### 1.13 Files on disk

`<state>` is `dirs::data_dir()/noa/web-preview`, 0700. `<state>/settings.json` holds the browser override. `<state>/<key>/profile-<pid>/` is deleted when the session ends. `<state>/<key>/shots/` keeps the newest 100 PNGs, because prompts already sent point to them. `<state>/<key>/last-id` holds the last ID given out (1.8).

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
pub struct Viewport { pub width: u32, pub height: u32, pub mobile: bool, pub custom: bool }  // wp-session: no scale; custom is new
impl Viewport {
    pub const SCALE: u32 = 2;     // wp-session: the one device scale (1.3)
    pub const MOBILE: Viewport;   // 390 × 844, mobile
    pub const TABLET: Viewport;   // 820 × 1180, mobile
    pub const DESKTOP: Viewport;  // 1280 × 800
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
pub struct PromptDraft { pub revision: u64, pub text: String, pub screenshots: Vec<PathBuf>, pub shortened: bool }  // wp-marks, J1: revision

pub struct SessionView {
    pub revision: u64, pub identity: PathBuf, pub phase: Phase, pub browser: Option<String>,
    pub url: String, pub title: String, pub load: Load, pub can_go_back: bool, pub can_go_forward: bool,
    pub viewport: Viewport, pub frozen: Option<FrozenFrame>,
    pub console_seq: u64, pub network_seq: u64, pub feedback_revision: u64,
    pub live: u64,                                                 // wp-input, J10: the live stretch (1.8)
    pub target: u64,                                               // wp-input, J17: what the windows show (1.8)
}
pub enum ImageFormat { Jpeg, Png }
pub struct FrameMeta {
    pub seq: u64, pub format: ImageFormat, pub css_width: f64, pub css_height: f64, pub frozen: Option<u64>,
    pub live: u64,                                                 // wp-input, J10: the live stretch (1.8)
}
```

`wire.rs`:

```rust
pub enum HistoryStep { Back, Forward, Reload, Stop }
pub enum Button { Left, Middle, Right }
pub struct Mods { pub shift: bool, pub ctrl: bool, pub alt: bool, pub meta: bool }
pub enum InputEvent {                                              // held as lists: wp-input, J16 (1.7)
    Move { x: f64, y: f64, held: Vec<Button>, mods: Mods },
    Press { x: f64, y: f64, button: Button, count: u32, held: Vec<Button>, mods: Mods },
    Release { x: f64, y: f64, button: Button, count: u32, held: Vec<Button>, mods: Mods },
    Wheel { x: f64, y: f64, dx: f64, dy: f64, held: Vec<Button>, mods: Mods },
    Key { key: String, code: String, key_code: u32, text: Option<String>, command: Option<String>, mods: Mods },
    Insert { text: String },
}
pub enum Request {
    Attach, Status, Open { url: String, viewport: Option<Viewport> }, History { step: HistoryStep },
    SetViewport { viewport: Viewport },                             // a preset
    Resize { width: Option<u32>, height: Option<u32> },             // wp-session: None keeps what the host has (1.8)
    Restart { browser: Option<PathBuf> }, Close,
    Input { live: u64, event: InputEvent },                         // live: wp-input, J10 (1.8)
    Click { target: Target, button: Button, count: u32 },
    Type { text: String, target: Option<Target>, submit: bool },
    Console { filter: ConsoleFilter }, Network { filter: NetworkFilter },
    Inspect { target: Target }, Evaluate { expression: String }, Screenshot { full_page: bool },
    Freeze, Unfreeze, FeedbackList,
    FeedbackAdd { frame: u64, mark: MarkRequest, comment: String },  // frame: FrameMeta::frozen of the picture marked
    FeedbackEdit { id: u64, comment: String }, FeedbackDelete { id: u64 }, FeedbackClear, FeedbackPrompt,
    At { target: u64, request: Box<Request> },                       // wp-input, J17: aimed at SessionView::target (1.8)
}
impl Request {
    pub fn at(self, target: u64) -> Request;
    pub fn inside(&self) -> &Request;                                // the request itself, without its number
}
pub fn replaced_by_another_open() -> Error;                          // wp-input, J17: the answer to an accepted Open that a newer one replaced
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

pub fn identity_of(directory: &Path) -> Result<PathBuf>;        // names the session; permits nothing
pub fn file_root_of(directory: &Path) -> Result<Option<PathBuf>>;  // as Git names it; None outside a worktree, or when Git gives no answer
pub fn key_of(identity: &Path) -> String;                       // 24 hex digits of SHA-256
pub fn socket_path(identity: &Path) -> Result<PathBuf>;
pub fn state_dir(identity: &Path) -> Result<PathBuf>;
pub fn private_dir(path: &Path) -> Result<()>;                  // creates 0700, refuses links and other owners
pub fn write_private(path: &Path, bytes: &[u8]) -> Result<()>;  // atomic, 0600
pub struct Lease;
impl Lease { pub fn try_acquire(path: &Path) -> Result<Option<Lease>>; }

pub fn normalize(input: &str, file_root: Option<&Path>) -> Result<String>;   // what a person or an agent enters → a checked URL
pub fn check(url: &str, file_root: Option<&Path>) -> Result<()>;             // http, https, file inside the root; None: no file: URL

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
pub struct Config {
    pub identity: PathBuf, pub file_root: Option<PathBuf>,
    pub state: PathBuf, pub browser: Option<PathBuf>, pub lease: Duration,
}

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
    pub fn connect(identity: &Path) -> Result<Option<Client>>;       // None: no host is running
    pub fn connect_or_start(identity: &Path) -> Result<Client>;
    pub fn request(&mut self, request: &Request, timeout: Duration) -> Result<Answer>;
}
pub struct Link;                                                     // implements HostLink
impl Link { pub fn open(identity: PathBuf, wake: Arc<dyn Fn() + Send + Sync>) -> Link; }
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
    pub fn list(&self, identity: &Path);
    pub fn send(&self, pane: &AgentPane, text: String);
    pub fn poll(&self) -> Vec<CourierEvent>;
}
```

`ui/panel.rs` (the contract between `ui/mod.rs` and the panels) and the panel types:

```rust
pub(crate) enum Mode { Browse, Annotate }
pub(crate) struct UiState {
    pub view: Option<SessionView>, pub lost: Option<String>, pub mode: Mode, pub demo: bool,
    pub console: Vec<ConsoleEntry>, pub network: Vec<NetworkEntry>, pub element: Option<ElementInfo>,
    pub feedback: Feedback, pub prompt: Option<Result<PromptDraft>>, pub selected: Option<u64>,
    pub resized: Asked,                                             // wp-session: SetViewport and Resize
    pub added: Asked,                                               // wp-marks, J6: FeedbackAdd
    pub inspected: Asked,                                           // wp-preview, J13: Inspect
    pub frozen: Asked,                                              // wp-input, J17: Freeze
    pub opened: Asked,                                              // wp-input, J17: Open of an address that a person typed
    pub wake: Arc<dyn Fn() + Send + Sync>,
}
/// What became of the newest request of one kind, by the number that `HostLink::request` gave it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum Asked { #[default] Never, Open(u64), Done(u64), Refused(u64) }
pub(crate) enum Action {
    Request(Request), FrameTaken(u64), SetMode(Mode), Select(Option<u64>), Copy(String), Notice(String), Reconnect,
}
/// The events of the window that `Screen::dispatch` of `WebPreview` hands to each panel before the tree has them, and carries out
/// and syncs as `handle` does (1.7): KeyDown, ModifiersChanged, Text, Composition, PointerDown and PointerUp.
pub(crate) fn reaches_the_panels_first(event: &Event) -> bool;
/// What one button or key offers, and what became of it since the press (1.8, J17). `Toolbar` and `Preview` hold one for each.
pub(super) struct Offered<T>;
impl<T: Clone + PartialEq> Offered<T> {
    pub fn new() -> Self;
    pub fn hear(&mut self, event: &Event);                          // from Panel::before_input
    pub fn follow(&mut self, offer: Option<T>);                     // from Panel::sync; another offer voids the held click
    pub fn newest(&self) -> Option<&T>;                             // the offer that `follow` or `go_on_as` was given last
    pub fn go_on_as(&mut self, offer: Option<T>);                   // the held click goes on under this offer
    pub fn is_rewritten_on_show(&mut self, rewrite: impl FnMut(&mut T));  // what the person typed counts as drawn
    pub fn is_drawn(&mut self);                                     // from Panel::placed
    pub fn taken(&self) -> Option<&T>;                              // what the input at hand does; None: nothing
}
pub(crate) trait Panel {
    fn build(tree: &mut UiTree, parent: WidgetId, state: &UiState) -> Self where Self: Sized;
    fn sync(&mut self, tree: &mut UiTree, text: &mut TextStore, state: &UiState);   // before every key, too: without news it leaves each widget as the last key left it
    fn handle(&mut self, message: &Message, tree: &mut UiTree, state: &UiState) -> Vec<Action>;
    fn woken(&mut self, _tree: &mut UiTree, _state: &UiState) -> Vec<Action> { Vec::new() }
    fn frame(&mut self, _meta: FrameMeta, _bytes: Vec<u8>) {}
    fn placed(&mut self, _tree: &UiTree) {}                         // after each layout and the messages it caused, and after each sync although it left nothing to draw
    fn before_input(&mut self, _event: &Event, _tree: &mut UiTree, _state: &UiState) -> Vec<Action> { Vec::new() }
}
// ui/preview.rs (wp-preview): the pointer state of 1.7
enum Period { Input(u64), Marks(u64), Nothing }                         // Input: the live stretch; Marks: the frozen picture
enum Right { Page { count: u32 }, Mark(Marking), Nothing }
struct Down { button: MouseButton, right: Right }
struct Seen { at: Point, now: f64, multi_click: (f64, f32), mods: Mods }
struct Pointer { period: Period, map: Option<PageMap>, down: Vec<Down>, /* last point, last press, what waits */ }
impl Pointer {
    fn begin(&mut self, period: Period);                                // row 18, then the new period
    fn place(&mut self, map: Option<PageMap>);                          // after each layout; None: the page is out of sight
    fn found(&mut self, over_the_area: Option<Point>);                  // after each layout: where on the area the toolkit says the pointer is
    fn cover(&mut self, is_covered: bool);                              // after each layout: whether something in front hides the layer (1.6)
    fn pressed(&mut self, button: MouseButton, seen: Seen) -> Vec<Told>;    // row 1, from Panel::before_input
    fn given(&mut self) -> Vec<Told>;                                   // rows 2 to 4, from the area, for the last `pressed`
    fn released(&mut self, button: MouseButton, seen: Seen) -> Vec<Told>;   // rows 10 to 12, from the same
    fn move_to(&mut self, at: Point, mods: Mods) -> bool;               // true when it waits for the next frame
    fn capture_lost(&mut self) -> (Vec<Told>, bool);                    // true: capture again
    fn wheel(&mut self, turn: WheelTurn) -> bool;
    fn flush(&mut self) -> Vec<Told>;
}
enum Told { Page { live: u64, event: InputEvent }, Dragged, Picked(Marking), Over(Option<(f64, f64)>) }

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

`Asked` becomes `Open(n)` when the window sends the request, and `Done(n)` or `Refused(n)` when the answer to `n` comes; an answer to an older number changes nothing but the notice. A lost connection makes it `Never`. Three errors are the answer only to an `Open` that the host had accepted, and make `opened` `Done(n)`, also when no view has told of the acceptance yet: `load_failed`, `browser_crashed` and `replaced_by_another_open()`. The last one has the code `conflict`, like the refusal during a freeze, so the window compares the whole error. Every other error makes it `Refused(n)`. A panel that needs to know whether its own request was answered reads this and never the session's content (0.3).

`testkit.rs` (for the library's unit tests): `FakeCdp` with scripted answers per method, a queue of events and a log of calls; `FakeLauncher`, which hands out `FakeCdp`s and fake processes; `FakeSession`, which implements `Session`.

### 2.4 The CLI

`web-preview-control <command> [--repo PATH]`; `--repo` defaults to the current directory. Options follow `workflow-control`: `--name value` or `--name=value`.

| Command | Does |
|---|---|
| `open URL [--viewport mobile\|tablet\|desktop\|WxH] [--timeout-secs N]` | Starts the host if needed, navigates, waits for the load (default 30 s) |
| `status` | The session, or `"running": false`; starts nothing. Its `viewport` has `width`, `height`, `mobile` and `custom` |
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

Every command but `open`, `status` and `serve` needs a running session. Output is one JSON object: `{"protocol_version":1,"ok":true,"result":…,"page":…}` with every page-derived value under `page`, or `{"protocol_version":1,"ok":false,"error":{"code":…,"message":…}}`.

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

Ten units. Four are merged. Five of the six open ones run one after the other, because each builds on files and types of the one before; `wp-send` runs beside them:

| Order | Unit | Findings | State |
|---|---|---|---|
| | wp-foundation, wp-browser, wp-control, wp-feedback | | merged at `91d2a33e`; their sections say what was built, and an open unit changes one of their files only where it lists it |
| 1 | wp-session | | open: finished on its branch but for 3.3 |
| 2 | wp-preview | J13 | open: finished on its branch but for 3.5 |
| 3 | wp-marks | J1, J2, J5, J6, J11, J14 | open |
| 4 | wp-input | J8, J9, J10, J15, J16, J17 | open |
| at any time before 5 | wp-send | J12 | open |
| 5 | wp-join | J3, J4, J7 | open |

J1 to J16 are what earlier units left, and J17 is what the reviews of `wp-input` found; each belongs to the one unit named here. `wp-preview` starts when `wp-session` is merged, and changes only the five files of its own branch and what J13 and the entrance for keys need (3.5). What the pointer state needs from merged files (every press of the window, the list of held buttons, the number of the live stretch) is work of `wp-input`, one row of its table each (J15, J16, J10). `wp-send` changes two files that no other unit before `wp-join` lists. `wp-join` starts when all others are merged and may touch the files of all.

Rules for every unit:

- Outside `widgets/web-preview` and `skills/noa-web-preview`, only wp-foundation (registration) and wp-join (documents) list files. Nothing in `crates/noa-ipc` or `docs/api` changes.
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

- **State**: merged.
- **Covers**: AC1, AC2 (which URLs may be opened), and the ground of AC7 and AC8.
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
  - `ran wire:: 5`, `ran outbox:: 5`, `ran policy:: 14`, `ran redact:: 8`, `ran paths:: 12`, `ran model:: 5`
  - `python3 -I -B scripts/check-widget-registration.py` prints `result: consistent` and exits 0
  - `python3 -c 'import json,sys; sys.stdout.write(json.dumps(json.load(open("dev/scaffold/registry.json")), indent=2, ensure_ascii=False) + "\n")' | diff - dev/scaffold/registry.json`
  - `test "$(cargo test -p noa-app --locked web_preview -- --list | grep -c ': test$')" -ge 4 && cargo test -p noa-app --locked web_preview`
  - `cargo test --manifest-path widgets/scaffold/Cargo.toml --locked`
  - `bash -n scripts/verify.sh && bash -n scripts/bundle-macos.sh`
  - `python3 -I -B scripts/check-diff-guards.py`
  - No package is new: `python3 -c 'import re,glob; p=lambda f:set(re.findall(r"name = \"([^\"]+)\"\nversion = \"([^\"]+)\"",open(f).read())); m="widgets/web-preview/Cargo.lock"; known=set().union(*(p(f) for f in glob.glob("widgets/*/Cargo.lock") if f!=m)); new={x for x in p(m)-known if x[0]!="web-preview"}; print(sorted(new)); raise SystemExit(bool(new))'`
- **Test cases that must exist**: a length over the limit is refused before allocation; a truncated message is an error and a clean EOF is not; a second frame replaces the first and is held until `frame_taken`; `file:///etc/hosts`, `file://host/x`, `..`, percent-encoded `..`, a symlink leaving the worktree, `javascript:`, `data:`, `blob:`, `about:blank`, `chrome:` and `view-source:` are refused as addresses; `localhost:3000` becomes `http://localhost:3000`; without a file root `normalize` and `check` refuse every `file:` URL and take `http` and `https`; `file_root_of` is `None` for `/`, for a temporary directory without `.git` that stands for HOME, for one with an empty `.git` directory, and for one whose `.git` is a bare repository (`git init --bare .git`), while `identity_of` is the canonical directory itself, and with this file root `normalize` and `check` refuse `file:///etc/hosts` and a file under that directory, once for each of the four; it is `None` too for a repository whose `core.worktree` names a directory that does not hold it, and, in a child process with `GIT_DIR` set to a real repository, for a directory outside every worktree; a file inside a worktree made with `git init` opens, and its file root is found from a subdirectory, and so for a linked worktree made with `git worktree add`; header names are matched without regard to case.

### 3.2 wp-browser

- **State**: merged. `wp-session` adds a launch flag, `wp-marks` changes how the pipes reach the guard (3.8, J14).
- **Covers**: AC2, AC7.
- **Prerequisites**: wp-foundation.
- **Files**: `widgets/web-preview/src/browser/find.rs`, `widgets/web-preview/src/browser/guard.rs`, `widgets/web-preview/src/browser/pipe.rs`, `widgets/web-preview/src/browser/chrome.rs`, `widgets/web-preview/tests/guard.rs`
- **Steps**:
  1. `find`: the order and the rules of 1.3, with the search roots as an argument.
  2. `pipe`: one reader thread that splits at NUL with a 64 MiB limit per message, a map of waiting call IDs, and a writer that ends with `Closed` on `EPIPE`. SIGPIPE stays ignored, as Rust sets it.
  3. `guard`: fd 0 is the lifetime pipe, fd 1 reports one JSON line each for `started` (with the pid) and `exited` (with code or signal), fd 2 is Chrome's stderr, and the CDP pipes come under the two numbers in its arguments, `guard PROFILE IN OUT BROWSER …`, both above 4. It moves them to 3 and 4 before it opens anything else, starts Chrome in its own process group, closes its own copies of 3 and 4, ignores SIGINT and SIGHUP, and treats SIGTERM like EOF. It holds a `Lease` on `profile-<pid>.lock`.
  4. `chrome`: creates the profile, sweeps abandoned ones, and starts the guard. `pre_exec` only clears `FD_CLOEXEC` on the two pipe ends for the browser and renumbers nothing, because `std::process::Command` reports an exec failure over a pipe of its own, which can have any number (3.8, J14). It keeps the last 4 KiB of stderr for the failure message and calls `Browser.getVersion` with a 15 s limit to confirm the start.
- **Acceptance**:
  - `ran browser:: 14`
  - `cargo test --manifest-path $M --locked --test guard`
- **Test cases that must exist**: a bad override is an error and not a fallback; split and joined messages; an answer that arrives during another `call`; EOF ends every waiting call. `tests/guard.rs` uses a shell script as the browser, which starts a child of its own and ignores SIGTERM: after SIGKILL of the process that holds the lifetime pipe, the script, its child and the profile are gone within 8 s; the script's `exited` report carries its code; the script reads fd 3 and writes fd 4.

### 3.3 wp-session

- **Covers**: AC2, AC3, AC4, AC5, AC7.
- **State**: open. The session itself is written and reviewed on `noa-workflow/run-1798011187901-630` (`9a2c46e9`); steps 2 to 5 are what is left.
- **Prerequisites**: wp-foundation.
- **Files**:
  - from its branch: `widgets/web-preview/src/session/host.rs`, `widgets/web-preview/src/session/page.rs`, `widgets/web-preview/src/session/devtools.rs`, `widgets/web-preview/src/session/inspect.rs`, and two flags in `widgets/web-preview/src/browser/chrome.rs`
  - merged files that steps 3 to 5 change: `widgets/web-preview/src/browser/chrome.rs` (the scale flag), `widgets/web-preview/src/model.rs` (`Viewport`), `widgets/web-preview/src/feedback/prompt.rs` (prints `Viewport::SCALE` as 倍率), `widgets/web-preview/src/wire.rs` (`Request::Resize`), `widgets/web-preview/src/ui/panel.rs` (`Asked`, `UiState::resized`), `widgets/web-preview/src/ui/mod.rs` (fills it), and, only in the `UiState` of their test benches, `widgets/web-preview/src/ui/debug.rs` and `widgets/web-preview/src/ui/feedback.rs`
  - `widgets/web-preview/tests/control_cli.rs`, for the `viewport` in the output of `status`
- **Not changed**: `src/cli.rs` and `src/service.rs`. `--viewport` still becomes `Open { viewport }`, `status` prints the `Viewport` as it is, and `may_change_the_session` counts every request it does not name as a change, so also `Resize`.
- **Steps**:
  1. `git merge --no-edit -X ours noa-workflow/run-1798011187901-630`. Only this document changed on both sides, and it already holds what the branch says, so it has to stay as it is here: `git diff --quiet HEAD^1 -- docs/specs/web-preview.md`. Run the crate's tests before anything else.
  2. `devtools`, secrets as 1.11 says. One function reads the raw `RemoteObject` and names the word it found; `shown_arguments` and `shown_exception` ask it first and make the display text only for an argument that passes. `written(argument, true)` and the parameter `shows_every_part` go, since they served the judgement of the text. Then the four names on their own.
  3. One device scale as 1.3 says, and live frames as 1.5 says:
     - `Viewport` loses `scale` and gets `custom`; `SCALES` in `host.rs` goes. `checked_viewport` takes the three presets and what `Viewport::custom` makes, and refuses every other combination.
     - `metrics_of`, `show_picture` and the clip of the full page use `Viewport::SCALE`. The clip scale is 8,192 ÷ (the longer side in CSS px × 2), at most 1, without `page_scale` (0.2).
     - `cast` takes its bounds from the viewport. A resize stops the cast, and it starts again at the browser's answer, with the size taken or, after a refusal, the one before. While a resize is unanswered nothing else starts it, a widget that attaches included.
  4. `Resize` as 1.8 says, in `host.rs` and `page.rs`: the missing side comes from `Page::asked_viewport`, without a running page from `State::viewport`. It is refused like `SetViewport` during a freeze. `SetViewport` and `Resize` answer with `Reply::Session`.
  5. `ui/mod.rs` sends both as `Waiting::Resize` and keeps `UiState::resized` as 2.3 says.
- **Settled, not findings**: an iframe of another process that shows nothing of its new document within 2 s is picked as a whole; pages of more than about 33,000 elements (1.10); a page that answers 401 does not open; a `Screenshot` in the instant of a redirect can time out, with its reason; `FeedbackPrompt` answers with an error until `wp-preview` brings `frame.rs`.
- **Acceptance**:
  - `ran session:: 200`, `ran browser:: 34`, `ran model:: 8`, `ran wire:: 8`, `ran feedback::prompt 15`
  - `ran-ui ui::tests 46`
  - `cargo test --manifest-path $M --locked`
  - `! git grep -n 'viewport\.scale' -- widgets/web-preview`
  - The live program of the reviews at the scale of the product. `LIVE` is the path of `session-live-scale2.rs`, which comes with the task; the directory `examples` is not committed. It ends with `0 wrong` and exit 0, also for `other-site`, `scroll-child` and `card`, which fail without the flag:

```sh
E=widgets/web-preview/examples; mkdir "$E"
sed 's/Viewport{scale:2.0,..Viewport::MOBILE}/Viewport::MOBILE/' "$LIVE" > "$E/still.rs"
cargo build --manifest-path "$M" --locked --example still --bin web-preview-control
T="${CARGO_TARGET_DIR:-widgets/web-preview/target}/debug"; D="$(cd "$(mktemp -d)" && pwd -P)"
"$T/examples/still" "$T/web-preview-control" "$D"; echo "exit $?"; rm "$E/still.rs" && rmdir "$E"
```

- **Test cases that must exist**, new, each failing before its step:
  - A table over the kinds of preview: array, typed array, map, set, object, error, nested, overflow, and an argument without a preview. For each kind a sensitive name as a property name, as a value, as a key or value of an entry, and in the description or class name, wherever that kind has the place; the value is in no stored entry, the word is named, and the arguments before and after stay. `Object.assign([1], {Authorization: "x"})` and `Object.assign([], {sessionId: "x"})` are two of its rows.
  - `[1, 2]`, `[1, 2, …]`, a `Uint8Array`, a `Map` of plain words, `{a: 1}` and a `SyntaxError: Unexpected token` with the preview of its stack and message are shown as on the branch.
  - The four names, each with no sign, `:` and `=`, in lower and upper case and with spaces around, hide the next argument and not the one after it; `sessionCount:`, `tokenCount=`, `Session expired:` and `Authorization: Basic Zg==` hide nothing after them; a name as the last argument is harmless.
  - The launch arguments and every `Emulation.setDeviceMetricsOverride` carry the same scale.
  - A cast at 390×844 asks for 390 and 844, at 3840×2160 for 2560 and 2160. A resize gives stop, override, start in this order, and no start before the override is answered, also when a widget attaches meanwhile; after a refusal the cast has the old bounds.
  - A full page of 1200×10000 at `pageScaleFactor` 0.325 has the clip scale 0.4096. In `a_full_page_is_scaled_down_to_the_largest_side_of_a_picture` the expected scales stay.
  - `Resize` of the width and then of the height, both before the browser answers, ends at both new sides. Window A changes the width twice, window B the width, then A the height: the override has B's width. `Resize` with neither side makes 390×844 mobile a custom size that is not mobile. A merged size out of the limits is `invalid_request`, one during a freeze a `conflict`, and neither reaches the browser. Without a running page the size is kept for the next start.
  - The answer to a resize is the session with the new size, although no event was sent before it.
  - In the window: `resized` is `Open` from the request on, stays so at the answer to an older one, is `Done` or `Refused` at its own, and `Never` after a lost connection.
- **Changed tests**:
  - `a_viewport_outside_its_limits_is_refused_and_changes_nothing` loses its two cases with a `scale`, which cannot be written any more, and gets one with a mixed combination and one with `Resize`.
  - `what_follows_a_hidden_argument_is_judged_by_itself` expects `Accept: text/html` to be shown after `Cookie:`, which the four names now hide. The row moves to the test of the four names with the same three arguments: `Cookie:` and `Accept: text/html` are hidden as `cookie`, `retry` is shown. Its other five rows, `Cookie:` before `token=dummy` (hidden as `cookie` and `token`) and `Accept:` before `text/html` stay as they are.
- **Test cases on the branch that stay** (against `FakeCdp`): every screencast frame is acknowledged once and at once; a refused `file://` request, in a child session too; the page reported again by the browser; a main frame that commits `blob:`; a freeze with two clients; a late mark for an earlier picture; the lease; the rings; no value of a sensitive header in a stored entry. None of the branch's 191 session tests is removed.

### 3.4 wp-control

- **State**: merged.
- **Covers**: AC6, AC7.
- **Prerequisites**: wp-foundation.
- **Files**: `widgets/web-preview/src/service.rs`, `widgets/web-preview/src/client.rs`, `widgets/web-preview/src/cli.rs`, `widgets/web-preview/tests/control_cli.rs`, `skills/noa-web-preview/SKILL.md`, `skills/noa-web-preview/scripts/web-preview.sh`
- **Steps**:
  1. `service`: bind, permissions, lease, stale socket replacement and socket removal by inode, as `Server` and `SocketGuard` in `widgets/workflow/src/service.rs`. One reader and one writer thread per connection; the writer drains replies first, then the `Outbox`.
  2. `client`: a connect with a deadline as `connect_bounded` there; `connect_or_start` spawns `web-preview-control serve --repo=…` from the directory of the current executable and waits up to 10 s. `Link` runs on a thread of its own, calls `wake` for every event, and reconnects once.
  3. `cli`: the commands, output and exit codes of 2.4. `serve` joins `ChromeLauncher`, `Host` and `Server`, fills `Config` with `identity_of` and `file_root_of` of `--repo`, and handles the signals.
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
- **State**: open. Everything but steps 2 and 3 is written and reviewed on `noa-workflow/run-1798010907061-178` (`54f04cd4`). Why it failed three times: 0.3, points 1 and 2.
- **Prerequisites**: wp-foundation, wp-session merged.
- **Files**:
  - its branch: `widgets/web-preview/src/frame.rs`, `widgets/web-preview/src/ui/toolbar.rs`, `widgets/web-preview/src/ui/preview.rs`, `widgets/web-preview/src/ui/geometry.rs`, `widgets/web-preview/src/ui/surface.rs`
  - J13, moved here from `wp-input`, for `UiState::inspected` alone: `widgets/web-preview/src/ui/panel.rs`, `widgets/web-preview/src/ui/mod.rs`; and, only for its value in their test benches, `widgets/web-preview/src/ui/debug.rs` and `widgets/web-preview/src/ui/feedback.rs`
  - the entrance for keys (1.7), the part of J15 that keys need: `widgets/web-preview/src/ui/panel.rs`, `widgets/web-preview/src/ui/mod.rs` and the test benches in `widgets/web-preview/src/ui/`
  - this document, for the move of J13, the one outline of 1.10, the entrance for keys and the custom size
- **Not changed**: every other merged file. The unit calls what 3.3 has put there (`Request::Resize`, `UiState::resized`).
- **Steps**:
  1. `git merge --no-edit noa-workflow/run-1798010907061-178`. It merges without a conflict. Give the `UiState` in the test benches of `preview.rs` and `toolbar.rs` its `resized`, and their `Viewport` what 3.3 made of it, and run the crate's tests before anything else.
  2. The pointer: `Pointer` with the table of 1.7, as far as this unit can see (next point). `PageArea` and `Preview` hold the same `Rc<RefCell<Pointer>>`. The area passes on every event it gets, emits what comes back, and captures as it is told. `Preview` calls `begin` in the one place that decides what the picture takes (`Display::decide`), at another scale and at another picture, and `found`, `cover` and `place` after each layout. `Begun`, `Touch`, `Click`, `PageArea::takes`, `PageArea::turn`, `Display::turn`, `serve` and `count_click` go. The composition and the hover question belong to the period and are dropped by `begin`. Write the test of the random sequences first and see it fail on the code of the branch.
  3. `toolbar`: the size as 1.8 says, with no memory of requests.
     - The segment and the visibility of the two fields follow `SessionView::viewport` alone. The segment is set only where it differs from the session: setting it takes back the one that the arrows chose, which Space is about to take. A preset sends `SetViewport`, カスタム sends `Resize` with neither side.
     - `Side` holds its field, its range and one `Shows`: `TheSession`, `WhatIsTyped` or `WhatWasApplied`, the three rows of 1.8. A `TextChanged` of the field makes it `WhatIsTyped`, and so does a composition, which the toolkit tells of by no message, so `Toolbar` hears of it and of Escape in `Panel::before_input`. `sync` turns `WhatWasApplied` into `TheSession` once `resized` is not `Open`, and writes the length of the session into a field that shows `TheSession`, where it differs. Only two others write into a field: `apply`, which puts the length sent in place of the text, and `keep_a_composition_without_the_focus` (1.8).
     - `Toolbar` keeps the last viewport of the session, because a lost connection takes the view away and both sides show it then.
     - The two fields and 適用 fit beside the segments in the narrowest window. With larger text they go to a line of their own.
     - `asked`, `is_custom`, `shown_viewport`, `Side::settled` and `Side::is_behind` go.
  4. J13: `ui/mod.rs` treats `inspected` as it treats `resized`. `Open` has the number of the request, `Done` and `Refused` come by that number alone, and a lost connection makes it `Never`.
  5. The outline as 1.10 says. `Preview` keeps one question with its point and its number, which belongs to the period and is dropped by `begin`. `outdated_element`, `allocation_of`, `outline_at` and `leave_the_next_answer_to_another_panel`, which guessed whose an answer is, go. `PageMap` makes the region.
  6. The entrance for keys, which presses and releases take too since 3.9. `WebPreview` overrides `Screen::dispatch`: an event that `reaches_the_panels_first` names goes to `Panel::before_input` of each panel, the actions are carried out and synced as `handle` does, and then `dispatch` does what the trait's own does, in the same order. `Preview` answers with what waits and with nothing else. The area sends nothing of what waits at a key by itself. `take_the_input_that_waits` in the toolbar stays for presses and assistive technology, which reach a panel by a message alone, and takes nothing at a message of the area itself: what the area has told goes before what waits behind it.
  7. The messages of a layout. `WebPreview::prepare` handles them after each `UiTree::prepare` and lays out again, until none is left (1.7). `Preview` does not wake the window for what the area told in a layout.
  8. The order of 1.7. `woken` lets `Preview` drop the frame of a page that is gone and syncs the panels after each event of a poll, and wakes them once after the last, because `Panel::woken` may ask the host for something.
- **What the table lacked until wp-input** (J10, J15, J16) is in 3.9. It holds as written in 1.7 since then.

- **Also left to a later unit, not a finding here**: the ways to know one's own mark (J6, wp-marks).
- **Acceptance**:
  - `ran frame:: 9`
  - `ran-ui ui::geometry 10`, `ran-ui ui::preview 86`, `ran-ui ui::toolbar 19`, `ran-ui ui::tests 46`
  - `git diff --quiet "$BASE" -- widgets/web-preview ':!widgets/web-preview/src/frame.rs' ':!widgets/web-preview/src/ui/toolbar.rs' ':!widgets/web-preview/src/ui/preview.rs' ':!widgets/web-preview/src/ui/geometry.rs' ':!widgets/web-preview/src/ui/surface.rs' ':!widgets/web-preview/src/ui/panel.rs' ':!widgets/web-preview/src/ui/mod.rs' ':!widgets/web-preview/src/ui/debug.rs' ':!widgets/web-preview/src/ui/feedback.rs'`, where `BASE` is the commit the unit started from
  - `cargo test --manifest-path $M --locked`
  - `! git grep -nE 'pressed_earlier|outlasts_a_release|is_an_answer|is_behind' -- widgets/web-preview/src/ui`
  - `! git grep -nE 'outdated_element|allocation_of|outline_at|leave_the_next_answer_to_another_panel' -- widgets/web-preview/src/ui`
  - `for d in preview missing crashed failed; do cargo run --manifest-path $M --locked --bin web-preview -- --demo=$d --snapshot="$TMPDIR/wp-$d.png" || exit 1; done`; the unit looks at each picture
- **Test cases that must exist**, new, each failing on the code of the branch or with its rule taken out:
  - **Random sequences against a second model.** The test drives the window itself through `Screen::dispatch`, so that captures, focus and the way of a key are the real ones. Steps: press and release of three buttons at two places close together, one far away and one in the margin of the area; a release outside the area, with and without the capture; move inside, in the margin and outside; wheel inside and in the margin; hide the page area and show it; open something in front of a part of the page and close it; switch to the other pane and back by keys, with the pointer left where it is; press a key that emits no message, with the focus on the page, in the address or nowhere; click 戻る, choose a pane and move the focus to the page or the address by assistive technology; hold ⌘ and let go of it; wait 0.1 s, or longer than a double click; and each end of a period in 1.7 that this unit sees, followed by its next picture, some of them with a move still waiting. At least 500 fixed seeds of 60 steps, from a small generator in the test (no new dependency), and a failure prints the seed and the steps. The model keeps only the list of what happened and reads each answer off it, without a type or a field of `Pointer`:
    - a button is down when the last thing the area was told of it is a press, and the area has not lost the capture since, other than by a release;
    - it counts for the page when that press was inside and in the present period;
    - a move is a drag with exactly the buttons that count, the last of them as `held`; else nothing when any button is down; else a hover when inside; one that waits when the period ends is never sent;
    - a release, and a loss of the capture that is not due to one, gives a `Release` for exactly the buttons that count, in the step in which it happens;
    - every key sends what waits, in the step in which it is pressed;
    - the wheel turns that wait are summed as long as ⌘ is held or not held, and go with the move that waits in the order in which the last of each was made;
    - the count of a press is the length of the run of presses that the page got, of one button, each close enough to the one before;
    - while annotating without a pick, with no button down and nothing in front of the page, a wait asks about the point under the real place of the pointer, wherever the page was in the meantime, once the area was told of the pointer in the present period.
    After every step the requests sent, the open mark, and whether the area has the focus and the IME are the model's.
  - With an old right button held over each end of a period that this unit sees: a new left drag sends every move with `held` = Left and its release; the release of the right one sends nothing and ends nothing; and after the left release, moves send nothing until the right one is up.
  - **A release that never came, and one that did.** The right button goes down on the page, then the page is frozen and goes on. Without any release event: moves send nothing, a left click and a wheel turn reach the page; the next right press sends its `Press` with the count 1 and no `Release` before it; and the first move after its release hovers. With the release seen while the page was frozen: the first move after the next live picture hovers. Within one period, without the freeze: the next right press sends the missing `Release` first, then its `Press`.
  - A press in the margin of the area: moves inside while it is held send nothing, and after its release they hover again.
  - A move and a wheel turn that wait when the page is frozen without a key or a press of this window are not sent after it, also when assistive technology presses 注釈.
  - **A key before the frame**, on the window itself through `Screen::dispatch`. A wheel turn, a key, a move and another turn: the first turn arrives at the key at its own point, the second one alone at the next. With the focus on the page, in the address, in a side of the size, on a button, on the switch of the panes, on a list, in an open menu, in an open sheet, in the text of the prompt, in a field of the debug panel and nowhere, each for a key that is used without a message, one that is used with a message and one that nothing uses; and for a text and a composition. In the comment, where no turn waits, the region being dragged follows at the key. A freeze by another window right after the key loses nothing, and the key that switches to annotating sends the turn before `Freeze`.
  - A wheel turn and a drag that leaves the page in one frame arrive in this order, into the margin of the area and out of the area. A move and the turns before and after it, with a button held and without, also under other modifiers, arrive in the order in which the last of each was made, and a release at a loss of the capture is at the last of them.
  - A wheel turn that waits goes before what the toolbar sends for ⌘[, ⌘] and ⌘R, with the focus on the page, in the address and nowhere, and for 戻る and an address entered by keys. A key that the window keeps sends it at once, with the focus on the page and nowhere, also when the key asks nothing of the host: ⌘L, and ⌘[ without a page to go back to. The selector of an element that is entered in the debug panel goes after it. Turns before, with and after ⌘ are not summed.
  - **A page that goes away under a held button**, on the window itself and without an event after it: by keys to the other pane, and by a window that gets narrower than 900 points, with each button and with two. The `Release` is sent in the frame that hides the page and once, also when another scale or a freeze by another window reaches the window right after it. When a crash or a lost connection comes before that frame it is not sent. After either, nothing is sent, neither then nor on the next connection.
  - **A loss and the next connection in one poll**, on the window itself, with and without a frame, with the page on show and hidden: no turn, key, drag or release of before reaches the next connection, and a width that was being typed is given up.
  - **A typed side and the focus**, on the window itself, for both sides, with and without a frame: Tab, ⇧Tab, ⌘L, a press on the address, on the page and on 戻る, the switch of the panes by keys, the focus and 戻る by assistive technology. No size is sent, the text is still there, and 適用 then sends it once. The notice of the last action stays until then, and the frame that applies the side draws none. After a loss and the next connection, in one poll or one by one, and after another window chose a preset, both sides show the session and nothing is sent.
  - **Every way to apply**, on the window itself: 適用 by a press, by Tab and Space and by assistive technology, Return in the field that was typed and in either one, for a typed width, a typed height and both, before a frame, answered and not. One `Resize` carries exactly the typed sides, and nothing is sent at a second time.
  - **A composition and the focus**, on the window itself, for both sides, over the whole length, within it and behind it, with and without another window that sets the side, with and without a frame: a press on the other side, on the address, on the page, beside every control, on the switch of the panes and one that begins on 適用 and ends elsewhere, and the focus and 戻る by assistive technology. No size is sent, the field shows what it showed, and 適用 then sends it once. 適用 by a press and by assistive technology during the composition sends what the field shows, or nothing when that is no number. ⌘Z and ⇧⌘Z afterwards do what they do after a commit. A press on the field leaves the composition open, and a preset gives it up.
  - **A third click after a change**, on the window itself and before a frame: another window, a refusal, Escape, Return, a digit, more digits and Backspace change a side between the second click and the third, another page the address, a digit the search, a new prompt the prompt and another window the comment of an annotation. The third click selects the whole text that is there now, sends nothing, and the change is drawn. A series of clicks, also one that starts over or goes on elsewhere, selects the same in a side, the address, a prompt and a comment of several lines whether or not something was heard before each click, and a drag from a third click on the page sends the same.
  - **A press while the toolbar is about to move**, on the window itself at a width at which the start and the end of a load move the fields to another line: the load turns, and before the frame one to four clicks fall on the width, the height or the address, and ⌘A and 700 follow. The page gets nothing, and the field holds 700. A composition in a side stays open at up to three clicks on that side and becomes text at a press on the other side, on the address or beside the page, and 適用 then sends it once. 適用 is pressed where it was shown. A third click selects the text of a side that another window changes at the same time, also when the pointer moves by a point before it is released.
  - **What is held back against what comes later**, on the window itself, as two tables of the requests sent. While browsing: a move, a turn, a held button, a typed width and a typed height with the focus on them and elsewhere, an address and a composition. While annotating: a drag, the hover question, a comment and a composition in it. Each against a key, a text, a press, also on 適用, clicks and a move of the focus by assistive technology, a layout, a frame, views, a size, a preset, a freeze and a crash that come and go in one poll, the end of a freeze and the next one in one poll, another picture, the loss and the next connection. The selector, the changed comment of an annotation and an armed deletion are sent by their own button alone.
  - **A preset is the only request.** A side is typed, for both sides and the three presets, chosen by assistive technology, by keys and by a press, answered and refused: the preset alone is sent, both sides show the session at once, and no input, layout, frame or answer after it sends anything.
  - **What a panel asks for by itself**, on the window itself: a pick whose question gave way to the selector of the debug panel, and the answer or the refusal of the selector in one poll with nothing else, another title, the end of the freeze, that and the next freeze, another freeze, a crash with and without its end, a loss with and without the next connection. Only the first two ask about the pick again, once, and nothing asks later. A pick that is listed in the same poll is not asked about. A list that a later view of the poll outdates brings no prompt, and the prompt comes once with the next list. The frame of a page that crashed is acknowledged once, on the next connection never, and is not shown. Random: picks at two points, the selector, polls of up to four of these events and the next picture; after every step the requests and the outline are those of a model that decides after the last event. At least 500 fixed seeds of 60 steps.
  - **News about a side that is typed.** The focus goes elsewhere by ⌘L and by assistive technology, for both sides, in one poll and in a poll for each event: another title; another window sets the side, the other one or both, sets the side and takes it back or sets it again; a preset or a freeze comes and goes; an answer to an older request, with the length asked for or another one, or its refusal, before, with or after another window. Only the preset and the freeze end the typing. In every other case the text is unchanged, 適用 sends it once, and its answer is then on show in both fields. A notice of what assistive technology did stays, and a row that it selects stays selected, wherever the focus was.
  - **A refusal of a size.** Both sides are applied and one is typed over: the refusal of the older request takes neither back, the refusal of the newest brings the other side back to the session. The refusal comes before, between or after the digits of the next value, with that side selected again or not: 適用 sends what the field shows, also the length refused and the length of the session. The caret, a selection made backwards, also with the refusal before the frame of its key, an emptied field and a composition stay as they were.
  - **At the limits.** A side is typed as it was, 200 and 3840 or 200 and 2160, an arrow key is pressed and another window sets 900, also after a refusal: nothing is sent, the session keeps 900, and Escape shows it.
  - **What ends the typing.** Eight texts, the empty one, the refused length and its neighbours among them, each followed by one of fourteen inputs: ⌘L, Return, Tab, a press on the address, on the page, on a preset, on 適用 and on the right edge of the field above and below, Escape, ↑, ↓, Page Up and Page Down. Only Return and 適用 send the side, only they, the preset and Escape end the typing, and everything else changes nothing. Escape in either field, the three presets in the three ways, a preset of another window that stays or goes, 注釈 by a press and by assistive technology, a freeze of another window that stays or goes, a load that fails or leaves the page blank and stays so or is followed by the next one, a crash, a loss and the next connection, with one side typed, with both, and with an applied one unanswered: both sides show the session, 適用 is disabled, and neither side is sent. A side typed again before its answer or its refusal keeps what is typed.
  - **News between any two inputs**, on the window itself: digits, a selection made backwards, a composition that is committed and one that is given up, ⌘Z and ⇧⌘Z, begun with a digit and with a composition. A refusal, an answer, an answer with another length and a view of either side after every input, before its frame: the text, the selection and the composition are those of a window that heard nothing.
  - **Random editing with and without news.** Two windows get the same digits, moves, selections, deletions, ⌘Z, ⇧⌘Z and compositions; one of them also hears a refusal, another window's side and titles, before the frame of the key. After every key the text, the selection and the composition are the same in both, and 適用 is enabled from the first change on. Then one of the fourteen inputs follows, also during a composition, and the requests and the text are those of 1.8. At least 500 fixed seeds of up to 24 keys.
  - **Random sizes on the window itself.** Steps: go into a side, type, also no number and nothing, with a refusal or answers between two digits, compose a length and leave it open for a press on the address, on the other side or on 適用 or for assistive technology, Return, 適用 in the three ways, Escape, an arrow or a page key, move the focus by ⌘L or by assistive technology with and without a frame, choose a segment in the three ways, ⌘R, 戻る by assistive technology, a frame, another window sets a side or a preset, sets a side and takes it back or freezes the page and lets it go on, another title, one to four answers in one poll, a refusal with one and with two requests open, a loss with the next connection. In every other seed the window has the width at which a load moves the fields, and the load turns before half of the steps, without a frame. After every step and every digit the requests, both fields and 適用 are those of a model that keeps only the list of what happened. At least 500 fixed seeds of 60 steps.
  - **A sync without news**, on the window itself: after each of the arrows, Home, End, a selection and a text in every widget that can hold the focus, with one pane, with two, with a custom size, without a browser and with a comment being written, it draws nothing else. ← and → on 画面サイズ and then Space ask for タブレット and カスタム, also with a turn or a view of the same size between the two keys, and the segment stays デスクトップ until the answer.
  - **Random sizes with two windows.** Two toolbars, a host of a few lines that merges as 1.8 says, answers in order, and views of which any may be left out except the last. Steps: type either side in either window, also beyond the range, no number and nothing, go into one, Return, 適用 by a press and by assistive technology, Escape, an arrow key, move the focus away in three ways, choose a preset or カスタム, also by assistive technology, deliver a view or an answer. After every step the request, both fields and 適用 are those of the same model. At the end, with everything delivered and both windows applied or given up, each side is the one that reached the host last, and both windows show it. At least 500 fixed seeds of 60 steps.
  - By name: A applies the width up and down, one view arrives, B changes the width, A applies the height, and B's width stays. A applies the width and then the height before any view arrives, and both count. An answer to an earlier size does not undo later ones. After a refusal the fields show the session's size.
  - **Random marks against a second model.** Steps: pick at one of five points (parent, child, their edges, outside both), rest at one of them, drag a region, also over and along each edge, type, add, list the added mark, give up, also by assistive technology, move the focus by it, answer or refuse the oldest or the newest open question, let another panel ask, also by assistive technology, press a button of another panel that asks nothing, click the comment, change the width and the height of the window, also while a button that marks nothing is held on a point, open something in front of a part of the page and close it, switch to the other pane and back by keys, freeze again, lose the connection. After every step the outline is the one of 1.10 and no number of an annotation covers it, and every `FeedbackAdd` names the point or the region outlined, or nothing was outlined because its answer had not come. At least 500 fixed seeds of 60 steps, and a failure prints the seed and the steps.
  - By name: the pointer goes from a picked element to its parent and back, and the outline stays. A button of another panel that asks nothing is pressed before the answer about the pick, and the answer still outlines it. A drag from each edge outwards, on a white page, is drawn and sent as one region inside the picture, and so is the outline of an element 2 CSS px thin along each edge drawn. The window gets another width under a still pointer: the parent, nothing or the first element again is outlined, and a mark being written stays as it is. A drag ends beside the page, over the hint or over the comment, and the region is given up: the element that is then under the pointer is outlined, and so it is when the pointer was left on the comment. A region or an element behind the number of an annotation is outlined in front of it. J13: freeze, rest, answer, freeze again, rest at the same place, an equal answer: outlined, and not before the answer.
  - **A still pointer**, on the window itself and without an event of the pointer after the change. The pane is switched away and back by keys, with the page back at the same place, at another place, with the question answered or refused meanwhile, and with the first move of the period still waiting; the pane is switched by the pointer; the window crosses 900 points and back with either pane chosen; a popup and a sheet open and close over the pointer, and over another part of the page, with the page back at the same place, at another place and with the pointer moved meanwhile; a menu of the debug panel reaches the page; the right or the middle button is held, right after a move too, while the window gets another width, while the answer comes and while the page is hidden and shown; the comment closes because its last character is deleted; the side panel is dragged, also beyond the least width of the page; the window loses the focus; the pointer leaves the window, also right after the page is back; the next picture arrives and the pointer has not moved since.
- **Changed tests**: the one of a freeze by a key expects what waits before the `Freeze`. Those of the outline that expect the hovered element to be asked about or outlined while a mark is written expect what 1.10 says. Those of the toolbar that expect a `SetViewport` with both sides expect a `Resize` with one. Those of the custom size keep their sequences and expect what 1.8 says. `a_custom_size_is_typed_into_two_fields` expects `Resize` with neither side for カスタム; before the answer the segment is still デスクトップ and the fields are hidden; then it delivers the answer, 1280×800 with `custom`, and `resized` as `Done`, sees カスタム and the two fields, and goes on as before. `the_controls_stay_inside_the_narrowest_window` gets that answer too before it measures. The 81 tests of `preview.rs` stay; where one reads a field that goes, it reads what was sent instead. No test is removed; each keeps its sequence.
- **Test cases on the branch that stay**: the page's corners and centre at 390, 820 and 1280 wide, at `pageScaleFactor` 1 and 0.325; a press outside is not sent; the wheel sign; `a` a key event and `日本語` an `Insert`; one key for Space; a composition sends nothing; of ten frames put while the decoder is busy, at most two are decoded; the surface hides under a menu; a press on picture 1 gives `FeedbackAdd` with the ID of picture 1; a `conflict` keeps the comment; and every sequence that a review reported.

### 3.6 wp-feedback

- **State**: merged. `wp-send` teaches `send.rs` the screens seen on real panes (3.7, J12).
- **Covers**: AC4 (its view), AC5, AC7.
- **Prerequisites**: wp-foundation.
- **Files**: `widgets/web-preview/src/feedback/prompt.rs`, `widgets/web-preview/src/feedback/annotate.rs`, `widgets/web-preview/src/feedback/send.rs`, `widgets/web-preview/src/ui/debug.rs`, `widgets/web-preview/src/ui/feedback.rs`
- **Steps**:
  1. `annotate`: outlines with a light and a dark edge, so they show on any page, and a numbered badge with built-in bitmap digits. The rectangle is scaled by `image.width / css_width` and clipped to the image.
  2. `prompt`: 1.10. Japanese text. One section per frozen frame with URL, viewport and the absolute path of its screenshot, then one numbered entry per annotation. The limit as in 1.10.
  3. `send`: 1.10, behind a private trait, so that the order of the checks is tested without Noa. `Courier` runs on a thread of its own. The endpoint comes from the config, as `endpoint` in `widgets/verify/src/live/ipc.rs` reads it.
  4. `ui/debug`: コンソール, ネットワーク, 要素. Tables with a text filter, a level choice and 失敗のみ; the detail of the selected row; rows keep their selection when new entries arrive.
  5. `ui/feedback`: the list with edit and delete, the prompt in an editable text area or the reason there is none, 送信 disabled while the edited text is over `MAX_PROMPT_BYTES`, the pane menu (panes of this worktree first, each unusable one with its reason), 送信 and コピー. The `Courier` starts when the person first opens the pane menu, never in a demo.
- **Acceptance**:
  - `ran feedback::prompt 11`, `ran feedback::annotate 6`, `ran feedback::send 20`
  - `ran-ui ui::debug 8`, `ran-ui ui::feedback 8`
  - `cargo run --manifest-path $M --locked --bin web-preview -- --demo=debug --snapshot="$TMPDIR/wp-debug.png"`, and the same with `feedback`; the unit looks at each picture
- **Test cases that must exist**: HTML with runs of three to ten backticks, with a line that looks like a fence and with bidirectional controls cannot leave its fence; the prompt stays under its limit and says what was shortened; 20 comments of 2,000 four-byte characters give `too_large`, and after deletions the rest composes with every comment whole; without a prompt 送信 and コピー do nothing; a send that passes makes the calls of 1.10 in their order, with their options and the pause; each refusal of steps 2 to 5 sends nothing at all: another server instance, a pane that is gone or has exited, an unsupported agent, an agent that is not ready (`running`, `permission`, `input` with `blocked`, `error`, no report), a typed text, a collapsed paste, an input line that is not found; a faint placeholder counts as empty; a refused paste gets no Enter; after the paste, an agent that is now `running`, asks permission, is blocked, is another one or whose pane has exited gets no Enter, nor does a pane list that cannot be read, and each says that the prompt is in the input line and was not submitted; an Enter that Noa refuses says the same; an `OutcomeUnknown` for the paste is reported as uncertain and gets no Enter; one for the Enter is reported as uncertain; none of these is repeated; no request goes out before the button is pressed.

### 3.7 wp-send

- **Covers**: AC5 (sending to the panes that people really have), AC7.
- **State**: open. Finding J12.
- **Prerequisites**: the merged units only. It runs beside every open unit but `wp-join`, since none of them lists one of its files.
- **Files**: `widgets/web-preview/src/feedback/send.rs`, `widgets/web-preview/tests/fixture/pane-samples.json` (new)
- **Not changed**: the order of the send steps and their calls (1.10), `Courier` and `AgentPane`, and the screens of agy.
- **Finding.** Paths in the table are below `widgets/web-preview/src/`, but for `tests/`, which is `widgets/web-preview/tests/`. Every test is a unit test. Those that expect an empty line, a draft or the vim reason fail before their step; those that expect 入力欄が空か確かめられません hold already and have to stay so.

| # | Finding | Files | Step | Test |
|---|---|---|---|---|
| J12 | `send.rs` refuses every real pane | `feedback/send.rs`, `tests/fixture/pane-samples.json` | The screens of 1.10. The fixture is `pane-samples.json` of the task as it is, with every span, attribute and space; the tests turn it into the `Row`s of `noa_ipc` and type no sample by hand | See below |

- **J12, the samples**, span by span: `;` parts two spans, `␣` is one space, U+00A0 is the no-break space that Claude Code draws after its sign, and *faint* and *bold* are the attributes of the span. The fixture is equal to this; its JSON with sorted keys and without spaces has the SHA-256 `b59485962aac29ab5ecd38a41e3fa22a0c60ccbaafbb433f9cbce8a8d995e66e`.

| Row | Spans |
|---|---|
| Claude Code 0 | 176 × `␣` |
| Claude Code 1 | 176 × `─` |
| Claude Code 2 | `❯` U+00A0; 174 × `␣` |
| Claude Code 3 | 176 × `─` |
| Claude Code 4 | `␣␣␣project␣␣␣main␣␣␣`; `Model␣1.0␣` *faint*; `high␣␣`; `a␣session␣title` *faint*; 125 × `␣` |
| Claude Code 5 | `␣␣␣###-------␣30%␣`; `(~50t␣left)␣` *faint*; `␣␣$1.00`; `($0.10/m)␣` *faint*; `␣5h␣10%␣`; `->12:00␣` *faint*; 113 × `␣` |
| Claude Code 6 | `␣␣`; `--␣INSERT␣--␣`; `⏵⏵␣auto␣mode␣on␣`; `(shift+tab␣to␣cycle)`; 125 × `␣` |
| Codex 0 | 176 × `␣` |
| Codex 1 | `›` *bold*; `␣`; `Ask␣Codex␣to␣do␣anything` *faint*; 150 × `␣` |
| Codex 2 | 176 × `␣` |
| Codex 3 | `␣␣`; `GPT-6.3-Astra␣high`; `␣·␣`; `Standard`; `␣·␣`; `Context␣39%␣left`; `␣·␣`; `thread-1`; 115 × `␣` |
| Codex 4 | `␣␣`; `←` *bold*; `␣for␣agents␣·␣`; `?` *bold*; `␣for␣shortcuts`; 118 × `␣`; `⚠␣`; `2␣warnings`; `␣·␣`; `f2` *bold*; `␣to␣view`; `␣` |

- **J12, the tests**, on these two shapes. Both samples are empty and take the prompt with the calls of 1.10.
  - Claude Code stays empty with no status row, with five, and with status rows that read `❯ `, `下書き`, `[Pasted text #1 +20 lines]` or `? for shortcuts`, faint or not; with `? for shortcuts` or the mode text without a vim mode as the last row; with a plain space in place of U+00A0.
  - Refused with 入力欄に下書きがあります, nothing sent, one test each: a typed text on one row; `[Pasted text #1 +20 lines]` and `[Image #1]` in the input row, not faint and entirely faint; a typed U+00A0 after the separator; for Codex a typed text, and the faint pasted block.
  - Refused with 入力欄が空か確かめられません, nothing sent, one test each: a typed text on two rows, with the second row faint too; a permission question in place of the input; a menu below the input; no input line at all; an edge of its own in the status line; a last row that is no mode row; for Codex a model row or keys row that goes on without its separator.
  - Refused with the vim reason, nothing sent: `-- NORMAL --` and `-- VISUAL --`.
  - The merged tests stay as they are: `a_collapsed_paste_is_a_draft_even_when_it_is_faint`, `a_typed_text_is_never_pasted_over` (one row is a draft, more rows are unreadable) and the others of `send.rs`. One changes: `one_more_row_anywhere_in_a_known_empty_screen_leaves_it_unsure` leaves out the rows between the lower edge of Claude Code and its last row, which are the person's own, and keeps all others.
- **Steps**:
  1. Add the fixture. The tests of `send.rs` read it with `include_str!("../../tests/fixture/pane-samples.json")`; the product does not read it.
  2. The two samples as tests, which fail with 入力欄が空か確かめられません. Then the rows of Claude Code and its mode row, then those of Codex, each with its tests.
- **The report says**: no text was ever sent to a real pane; only empty input lines were seen on real ones, in one read that the person allowed. The unit reads no pane itself.
- **Acceptance**:
  - `ran feedback::send 60`
  - `python3 -c 'import hashlib,json; d=json.load(open("widgets/web-preview/tests/fixture/pane-samples.json")); h=hashlib.sha256(json.dumps(d,sort_keys=True,ensure_ascii=False,separators=(",",":")).encode()).hexdigest(); print(h); raise SystemExit(h!="b59485962aac29ab5ecd38a41e3fa22a0c60ccbaafbb433f9cbce8a8d995e66e")'`
  - `git diff --quiet "$BASE" -- widgets/web-preview ':!widgets/web-preview/src/feedback/send.rs' ':!widgets/web-preview/tests/fixture/pane-samples.json'`, where `BASE` is the commit the unit started from
  - `cargo test --manifest-path $M --locked`

### 3.8 wp-marks

- **Covers**: AC2 (a start that fails, J14), AC3 (the reason of a refused address, J5), AC5 (marks, prompts and their IDs: J1, J2, J6, J11), AC7.
- **State**: open. Findings J1, J2, J5, J6, J11 and J14. J5 is here and not with the input, because J6 needs it: `handle` clears the notice at every action, and on a frozen picture a pointer at rest asks about the element under it, so without J5 the reason of a refused mark would vanish as soon as the pointer rests on the page.
- **Prerequisites**: wp-session and wp-preview merged.
- **Files**, below `widgets/web-preview/`:
  - J14: `src/browser/chrome.rs`, `src/browser/guard.rs`, `tests/guard.rs`
  - J5: `src/ui/panel.rs`, `src/ui/mod.rs`
  - J11: `src/session/host.rs`, `src/session/page.rs`
  - J1 and J2: `src/model.rs`, `src/feedback/prompt.rs`, `src/session/host.rs`, `src/session/page.rs`, `src/ui/mod.rs`; and, only for the value of `PromptDraft::revision`, `src/wire.rs`, `src/ui/feedback.rs` and `tests/control_cli.rs`
  - J6: `src/ui/panel.rs`, `src/ui/mod.rs`, `src/ui/preview.rs`; and, only for `UiState::added` in their test benches, `src/ui/debug.rs`, `src/ui/feedback.rs` and `src/ui/toolbar.rs`
- **Findings.** Paths in the table are below `widgets/web-preview/src/`, but for `tests/`, which is `widgets/web-preview/tests/`. Every test is a unit test that fails before its step.

| # | Finding | Files | Step | Test |
|---|---|---|---|---|
| J1 | A prompt made right after an edit vanishes on that edit's own late notice | `model.rs`, `feedback/prompt.rs`, `ui/mod.rs` | `PromptDraft::revision`, filled in by `compose` from its `Feedback`; the window compares it as 1.10 says instead of guessing the revision from its own requests | The edit's answer, the prompt, the list and the notice in every order that keeps answers in the order of the requests: the prompt stays and nothing is asked again |
| J2 | Two quick additions and a prompt end with 注釈が再び変更されました although nothing changed later | `session/host.rs`, `session/page.rs`, and as J1 | `order_prompt` notes the lookups for marks (`Purpose::Annotation`) that are open when the prompt arrives, and composes when the last of them has ended (1.10). The question whether there is any annotation moves behind this wait. In the window, as J1: a prompt with a lower revision is asked for once more, and the message comes only when that one is outdated too | Host, against `FakeCdp`: one annotation at revision 1, then the element marks A and B and a prompt, with the answers to the two lookups held back one by one: no prompt before both have ended, then one of revision 3 with all three marks. The same when B is refused or times out (the prompt has A), when A is the first mark of all, when all marks are refused (注釈がありません), when a mark C arrives after the prompt (it does not hold it back), and when the session ends meanwhile (the prompt is refused). Window: the same order, with the notices separate and merged: the prompt stays and nothing is asked again. A change by another window after it: asked for once more, then the message |
| J5 | The reason for a refused address vanishes when the pointer moves over the page | `ui/panel.rs`, `ui/mod.rs` | `Action::is_deliberate`: false for `FrameTaken`, for `Inspect`, and for an `Input` that is a `Move`, `Wheel` or `Release`. `handle` clears the notice only when an action is deliberate, and a refused `Input` that was not deliberate leaves no notice | After a refused `Open`: moves, wheel turns, a release, a hover question and a taken frame leave the notice; a press, a key and a button each clear it. A refused move changes no notice, a refused press shows its reason |
| J6 | The panels cannot see that a mark was refused | `ui/panel.rs`, `ui/mod.rs`, `ui/preview.rs` | `UiState::added`. At `Done` the comment is cleared and the draft ends; at `Refused` or `Never` both stay, 追加 works again, and the status line has the reason. `SentMark`, `sent_earlier`, `newest_listed` and `finish_listed_adds`, which recognised a mark by its content, go | A refused mark keeps its comment and its outline and can be sent again; the answer to an earlier mark does not clear the comment of the next; two marks with the same comment; a lost connection. The present tests for recognised marks keep their sequences and get answers instead of lists |
| J11 | IDs must be higher after a new host | `session/host.rs`, `session/page.rs` | `last-id` of 1.8: `Shots` opens with the directory and the time, reads the file, and `next_id` writes it through `paths::write_private` before it returns the ID, as a `Result` that its four callers pass on | Unit: a host at the time 1000 freezes (1001) and adds three marks (1002 to 1004), makes no prompt and ends; the next one, at the time 900, freezes as 1005 and marks as 1006. The same after SIGKILL in place of the end, played by dropping the counter. A file that cannot be written gives `storage` and no ID; one that holds no number refuses the start. |
| J14 | `a_missing_guard_leaves_no_profile` failed once with `BrowserCrashed` for `Unavailable` | `browser/chrome.rs`, `browser/guard.rs`, `tests/guard.rs` | Cause, reproduced in a small program (29 of 3,000 starts with three threads that open files, 0 without): `pre_exec` puts the CDP pipes on 3 and 4 with `dup2`. `std::process::Command` reports a failed exec over a pipe of its own, and when another thread frees 3 or 4 after `hold_browser_numbers` has looked, that pipe gets the number and is overwritten, so the failed start counts as a start. The host stops using the two numbers: `pre_exec` only clears `FD_CLOEXEC` on the two ends, which lie above 4, and the guard gets their numbers as arguments, `guard PROFILE IN OUT BROWSER …`. The guard, which has one thread then, moves them to 3 and 4 and closes the originals before it starts the browser. `held_numbers` and `hold_browser_numbers` go | 1,000 launches with a missing guard while four threads open and close files: each is `Unavailable` and leaves no profile. `tests/guard.rs` hands the numbers over in the same way, and the browser has no other open descriptor than 0 to 4 |

- **Left to later units, not findings here**: what 3.5 leaves open for the pointer (J10, J15, J16), 再開 (J8) and the words for a crash (J9), all in `wp-input`. The scenario in real Chrome for J11 is part of `wp-join` (3.10).
- **Steps**: J14; J5; J11; J1 and J2; J6. Each is a commit with its test, and after each of them `cargo test --manifest-path $M --locked` passes.
- **Acceptance**:
  - `ran browser:: 34`, `cargo test --manifest-path $M --locked --test guard`
  - `ran session:: 204`, `ran feedback::prompt 15`, `ran model:: 8`, `ran wire:: 8`
  - `ran-ui ui::preview 88`, `ran-ui ui::tests 48`
  - `! git grep -nE 'SentMark|sent_earlier|newest_listed|finish_listed_adds|minimum_feedback_revision|held_numbers|hold_browser_numbers' -- widgets/web-preview/src`
  - `cargo test --manifest-path $M --locked`
- **Test cases that must exist**: those of the table.

### 3.9 wp-input

- **Covers**: AC2 (which failure it was, J9; a restart that a window did not see, J10), AC3 (J8, J10, J15, J16, J17), AC7.
- **State**: written. Findings J8, J9, J10, J15, J16 and J17. J13 has moved to `wp-preview` (3.5). With J10, J15 and J16 the pointer state of 3.5 becomes the whole table of 1.7.
- **Prerequisites**: wp-marks merged, and with it wp-session and wp-preview.
- **Files**, below `widgets/web-preview/`:
  - J15: `src/ui/panel.rs`, `src/ui/mod.rs`, `src/ui/preview.rs`
  - J16: `src/wire.rs`, `src/session/page.rs`, `src/ui/preview.rs`
  - J10: `src/model.rs`, `src/wire.rs`, `src/session/host.rs`, `src/session/page.rs`, `src/ui/preview.rs`; `src/ui/panel.rs`, because `Action::is_deliberate` reads the new `Request::Input`; and, only for the values of `SessionView::live` and `FrameMeta::live`, `src/testkit.rs`, `src/client.rs`, `src/outbox.rs`, `src/service.rs`, `src/cli.rs`, `src/frame.rs`, `src/ui/mod.rs`, `src/ui/feedback.rs`, `src/ui/toolbar.rs` and `tests/control_cli.rs`
  - J8: `src/ui/toolbar.rs`
  - J9: `src/ui/mod.rs`, `src/ui/preview.rs`
  - J17: `src/model.rs`, `src/wire.rs`, `src/session/host.rs`, `src/session/page.rs`, `src/ui/mod.rs`, `src/ui/panel.rs`, `src/ui/preview.rs`, `src/ui/toolbar.rs`; `src/service.rs`, because `may_change_the_session` judges the request inside; and, only for the values of `SessionView::target`, `UiState::frozen` and `UiState::opened`, `src/testkit.rs`, `src/ui/debug.rs`, `src/ui/feedback.rs` and `tests/control_cli.rs`
- **Findings.** Paths in the table are below `widgets/web-preview/src/`, but for `tests/`, which is `widgets/web-preview/tests/`. Every test is a unit test that fails before its step.

| # | Finding | Files | Step | Test |
|---|---|---|---|---|
| J8 | Window A freezes and closes, window B has no way to go on | `ui/toolbar.rs` | While the page is frozen and this window is in browse mode, the button 注釈 reads 再開, is enabled, and sends `Unfreeze`, since J17 with the number of its target. A held click follows the rule of 1.8 | A view frozen by another window: 再開 sends `Unfreeze` once; afterwards the button is 注釈 again. A click that begins on either word and ends on the other, with and without a frame in between, and with a key, a text or another button before the release, sends nothing. Neither does one that ends on the same word after the other one, or on another frozen picture |
| J9 | A page crash is announced as a browser crash | `ui/mod.rs`, `ui/preview.rs` | The host's reasons already name it: ページがクラッシュしました, ブラウザが終了しました with exit status and last line, ブラウザを起動できません. `what_the_page_does` puts ブラウザが異常終了しました before each of them; it shows the reason alone, and so does the card, whose title stays 異常終了しました | Unit: status line and card for each reason. |
| J10 | Coalesced views hide a restart and a freeze, during a navigation the old picture still takes input, and a press that the host refused is followed by its drag and its release | `model.rs`, `wire.rs`, `session/host.rs`, `session/page.rs`, `ui/preview.rs` | The live stretch of 1.8. `State` has one method that raises the number and publishes; it is called at `on_ready`, in `thaw`, in `fail_freeze`, at `HistoryStep::Stop` in `walk` or when `reserve` refuses it, in `on_commit` of the main frame, and where an `Input` of the present stretch is answered without having been sent: `reserve` refuses it, its time runs out in `waiting`, `stop_acting` drops it, or `Cdp::send` fails in `hand_over`. `Page` stops the cast and starts it again at each rise, for a document in `on_arrival` of the main frame or at the commit when `is_restored`; while a resize is unanswered (3.3) it leaves the start to that. `Cast` holds what the browser has confirmed, each start has a number that its answer is compared by, and `follow_the_cast` tries again and says when no picture comes (1.5). `show_frame` writes the number into `FrameMeta`. `start` compares `Input::live` before it sends. In the window `Period::Input` has the number of the view, the picture takes input only when it has the same, a frozen picture takes marks only when the view names it, every `Input` names the number, and `Shows::PastLive` stays only for a picture that a frame of a new connection has ended | See below. |
| J15 | A press spent on a menu or on another widget is not known to the page area | `ui/panel.rs`, `ui/mod.rs`, `ui/preview.rs` | The way of the keys (3.5, step 6) takes the pointer too: `reaches_the_panels_first` names `PointerDown`, `PointerUp` and `ModifiersChanged`, so `WebPreview::dispatch` hands them to `Panel::before_input` of each panel. `Preview` calls `pressed` and `released` there, and answers a key as before; the area only says `given`. `take_the_input_that_waits` then serves assistive technology alone. Rows 4, 13 and 14 now hold as written in 1.7, and `Seen::counted` goes | See below |
| J16 | With two buttons down the page is told that the one still held is up | `wire.rs`, `session/page.rs`, `ui/preview.rs` | `held` is a list in all four mouse events (2.3). `input_calls` makes `button` and `buttons` from the event alone, as 1.7 says; `click_at` of the command line sends it empty | Session: the arguments sent to Chrome for left down, right down, right up, left drag, a wheel turn and left up have `buttons` 1, 3, 1, 1, 1 and 0; both buttons in the other order; a click of the command line 1 and 0. Window: the random test compares the whole list |
| J17 | A request names no target. When another window replaced the page after the press, or while the request was on its way, 再試行, 再起動, 再読み込み, 再開 and the end of annotating acted on the new page; two addresses that differ only in what is hidden could not be told apart | `model.rs`, `wire.rs`, `service.rs`, `session/host.rs`, `session/page.rs`, `ui/panel.rs`, `ui/toolbar.rs`, `ui/preview.rs`, `ui/mod.rs` | `SessionView::target` and `Request::At` (1.8). `State::replace_the_target` raises the number and publishes; `begin_the_next_live_stretch` and `freeze` call it, `open` of the host and of `Page` once the address is accepted, `on_page_event` and `on_navigated` at every report that a load of the main frame has ended without a commit, and `on_page_event` at a move within the document behind a failure. `on_request` compares before anything else. In the window one `Offered` for each button keeps what the press was offered, and replaces the comparisons of words, addresses and stretches. The answer to `Freeze` is the view of `show_picture`, so its `target` names the freeze. The window keeps no `Status` behind it: `UiState::frozen` says whether the answer is there, and `on_freeze` compares the number with that of the newest view. `UiState::opened` says what became of a typed address, and `follow_url` puts the address of the session in its place (1.8) | See below |

- **J15, the tests.** The random test of 3.5, which goes through `Screen::dispatch` already, loses its limits of J15: the steps gain a press on another widget and a press with a menu open over the page area, which closes it. In its model a button is down when its last event anywhere in the window is a press, it counts only when the area was given that press and has not lost the capture since other than by a release, and any other press of the window breaks a run of clicks. By name:
  - A press on another widget, and one that closes a menu over the page: moves inside while it is held send nothing, and after its release they hover again.
  - On the real tree, 0.1 s apart and each released: presses at 14, at 20 to close a menu, and at 17 give the counts 1, nothing and 1. The same with the middle press in the margin.
  - A press on the button 注釈 sends what waited before it.
  - In `ui::tests`: a press through `Screen::dispatch` that closes a real menu reaches `Panel::before_input`, and the page gets neither it nor the moves until its release.
- **J10, the tests.** The random test gets the rise of the number as one more end of a period, with and without the view that would explain it. By name:
  - **A freeze that a window never saw.** In `ui::preview`: two benches, each behind a real `Outbox` of the library, and a host of a few lines that counts the number as 1.8 says (the fakes of `testkit.rs` exist only in the library's own tests). B holds the right button on the live picture; A freezes and goes on, and a live frame of the same size follows, before B takes anything from its outbox. B then sends nothing for the right button, neither a drag nor a release, and a new left press drags with `held` = `[Left]`. The same with 中止, and with a crash and a new launch, in place of the freeze; and with only the frame, or only the view, delivered first.
  - **A press that the host refused.** In `session::`, with `Host`, `FakeCdp` and two attached outboxes: an evaluation that does not answer holds A's freeze back; B's left press gets `conflict`; the freeze fails after its limit. B's move with `held` = `[Left]` and its release, still with the old number, are refused too, and `FakeCdp` gets no mouse event; then a right press, its drag and its release with the number of the newest view arrive. The same when the freeze succeeds and ends; and with a press refused because 256 requests are open, one whose time ran out behind a `Type`, and one dropped by an `Open`, each followed by a move and a release that do not arrive. In `ui::preview`: B presses left, then gets the view and the first picture of the next stretch: its move and its left release send nothing, and a new right drag names the new number and `held` = `[Right]`.
  - Session: the number rises at a launch, at the end of a freeze, at a failed freeze, at 中止, at a commit, at a restored page and once for any number of inputs given up in one stretch; a move within a document, a refused input of an older stretch and an input that Chrome answers with an error do not raise it. At each rise the order is stop, answer, start; a frame before the answer is dropped, and the next one carries the new number.
  - **Any order**, in `session::`: a window that follows the views and the frames as 1.8 says, behind a real `Outbox`, and the real `Host`. Steps: press, drag, release, take one view or frame, a frame, a freeze and its end, 中止, an evaluation, a `Type`, an `Open`, a commit, answers of the browser held back and given, a stop and a start of the cast that it refuses, and an input, a stop and a start that cannot be sent. At least 100 fixed seeds of 60 steps, which bring the page more than one input per seed: Chrome gets no drag and no release without its press, and at the end a press, its drag and its release arrive.
  - **What does not reach the browser**, in `session::`: a press that the queue does not take is followed by neither its drag nor its release, also when both are in the queue of the host already; the same after a 中止 that is refused because 256 requests are open. A stop that is refused, once and twice, lets no frame through before a later one is confirmed. A stop, a start or a resize without an answer, and a stop or a start that is always refused, show their reason, and the page comes back with a new picture once the browser answers; not during a freeze and not without a widget. An `Open` meanwhile starts a new browser.
  - **An old answer**, in `session::`: the answer to the start of the last cast, a success or a refusal, before and after the stop is confirmed, leaves the present start unanswered, so its reason is shown after the limit.
  - Window: the view of another freeze alone ends a drag and a press on the last picture; the release makes no mark, and the next picture takes a new drag, whether it or its view comes first.
  - Window: a picture of the next stretch at the same scale leaves the focus, one with other pixels or another CSS size takes it, whether the view or the picture comes first.
  - Window: a press between the commit and the first frame of the new page sends nothing, after it sends; keys go on without a new click; one view that merges crash, start and ready ends the old picture; 中止 by this window while a button is held: the move after the new view sends nothing.
- **J17, the tests.** By name:
  - Host: what raises the number and what does not, one row each. Each aimed request against every replacement (another address, one refused as a download, a download of the page itself, a reload, a freeze, the end of one and another, a restart, a crash and a new launch), on a live and on a frozen page: made before and handled after it, it gets `conflict` and `FakeCdp` sees no call. The same for two addresses that differ only in a hidden query value and only in user info; the new number then opens the second one. An address that is typed and reads like the one on show, which differs from it in either of the two, is opened as it was entered. An `Open` whose address the document has left since is refused, also when the address that came since reads the same: after a move within the document, at once and over other addresses, before a view has told it, and after a redirect that is shown late. An address that comes back raises nothing, and a frozen page keeps the number of its freeze.
  - Host: a load that fails as a refused download, with and without an `errorText`, with a net error and with an error of the protocol. It is told by the answer to `Page.navigate` alone, and by it and `Network.loadingFailed` in both orders; alone, while the page itself loads something else that fails before, between or after, and beside an older `Open` that stays unanswered. Each report raises the number: what was aimed before it gets `conflict` and `FakeCdp` sees no call. After the last one ⌘R and 再試行 are each carried out once. The same for pairs of addresses that Chrome writes otherwise or that read almost alike. A frame whose document fails raises nothing, and a load that commits nothing beyond its commit, also after a redirect and when its body breaks off later.
  - Host: a freeze that waits and one whose picture is taken. `Unfreeze` aimed at the view of that time gets `conflict`, `FakeCdp` sees no call and the freeze goes on; the answer is the view of the new picture, and its number ends the freeze. The number of a freeze that has ended ends none that came since, neither one on show nor one under way, nor one after a restart.
  - Window: every button of 1.8 that sends a number against the same replacements and addresses that read the same, with every view delivered and drawn, with only the last one, and with that one not drawn: the release sends nothing, a new click sends one request with the new number. The same for keys, ⌘R and Return included.
  - Window: another reason, title or size leaves the held click in force. A press on 再読み込み sends no 中止 and the other way round, and 中止 counts over a redirect. Two quick clicks on 戻る are two steps. A typed address is sent as it is, `[非表示項目]` in a path or a query included.
  - Window: a typed address that reads like the one of the session is sent and still loads, is shown, fails, ends with its browser or is replaced by one of another window, with the view first and with the answer before every view, and another window then opens a third that reads the same: Return in the field sends the address on show with its number. What is typed after the sending stays. So does a refused address, whatever replaces the target, an address that reads otherwise included; once the person has left the field, one that reads otherwise takes its place.
  - Window: the click that ends annotating, pressed and released at every point of these orders, drawn and not drawn: the picture before the answer and after it, after another document, ended before the answer, with a picture of another window before and after it, and refused with that picture in view. It sends one `Unfreeze` with the number of the own freeze or nothing, never the number of another freeze; 再開 then ends that one. Two windows in any order, at least 100 fixed seeds of 80 steps: an `Unfreeze` that the host carries out names the window's own freeze or the picture that was drawn when its button was pressed, and at rest a window annotates when the page is frozen by it, and only while the page is frozen. A press after the own freeze has ended does nothing to the next one. A freeze that is given up and wanted again before its answer is asked for once.
  - Window: 再試行 without a browser that is held while the path is changed, also back to what it was, sends nothing, and a new click sends the new path. A path that is not drawn yet counts for Return and for a click.
  - The wire format of an aimed request and of the number in a view, in both directions.
- **Left to a later unit, not findings here**: the scenario in real Chrome for J8, J9, J10 and J17 is part of `wp-join` (3.10).
- **Steps**: J15; J16; J10; J8; J9; J17. Each is a commit with its test, and after each of them `cargo test --manifest-path $M --locked` passes.
- **Acceptance**:
  - `ran-ui ui::preview 92`, `ran-ui ui::toolbar 20`, `ran-ui ui::tests 49`
  - `ran session:: 208`, `ran wire:: 8`, `ran model:: 8`
  - `! git grep -n 'cx\.click_count' -- widgets/web-preview/src/ui`
  - `! git grep -n 'ブラウザが異常終了しました' -- widgets/web-preview/src/ui`
  - `cargo test --manifest-path $M --locked`
- **Test cases that must exist**: those of the table, and those named for J15, J10 and J17 above.

### 3.10 wp-join

- **Covers**: AC1 to AC8.
- **State**: open. Findings J3, J4 and J7, the end-to-end test, the documents and the bundle.
- **Prerequisites**: all nine units before it merged.
- **Files**:
  - `widgets/web-preview/Cargo.toml` (the `[[test]]` entry)
  - `widgets/web-preview/tests/e2e.rs`, `widgets/web-preview/tests/fixture/index.html`, `widgets/web-preview/tests/fixture/wide.html`, `widgets/web-preview/tests/fixture/inline.html`
  - `docs/FEATURES.md`, `docs/SKILLS.md`
  - `docs/specs/web-preview.md` (deleted)
  - any file of the units before it, to repair what fails when the parts meet
- **Findings.** A test marked e2e is a scenario of `tests/e2e.rs`.

| # | Finding | Files | Step | Test |
|---|---|---|---|---|
| J3 | `Look::find` ends the node IDs of a click by selector under way | none | The queue on the session branch (`is_using_nodes`) already keeps lookups and clicks apart; `looks_and_clicks_use_the_nodes_of_the_page_one_after_the_other` tests it. Confirm it in Chrome | e2e: 40 rounds of a click by selector and an `Inspect` by selector sent at once over two connections; none is `not_found` |
| J4 | After SIGKILL of host and guard together, a helper process of the browser outlived 8 s in 1 of 39 trials | `tests/e2e.rs` | This case alone waits up to 180 s, looks every 100 ms and prints how long it took. The others keep 10 s | e2e, the four endings below |
| J7 | The live picture was checked by structure, never on screen | none | Open the bundled widget in a window on a Retina display, look, and attach a picture: the page is in its place and not upside down, it follows a resize and a move of the split, a menu lies over it, a card replaces it. When macOS does not let the agent take the picture, the report says so and a person looks | Column "Only a person can confirm" in 4 |

- **Scenarios for findings that earlier units have repaired.** Each has its unit tests there; here it runs in real Chrome.

| # | Repaired in | e2e |
|---|---|---|
| J8 | wp-input | two attached connections, the one that froze ends, the other sends `Unfreeze`, and live frames come |
| J9 | wp-input | kill the renderer, then the browser; `status` names the page, then the browser |
| J10 | wp-input | a link to a page that answers after 1 s and paints late; a press on the old place after the commit reaches neither page |
| J11 | wp-marks | freeze, three marks, `close`; the test then raises the number in the file by a day, so that the clock lies behind it; start again, freeze and mark: both IDs are higher than every one before and than the raised number |

- **Steps**:
  1. Make the whole crate build without a warning.
  2. `tests/e2e.rs` with `harness = false`, so its output is not captured. When `find` finds no browser it prints `e2e: SKIPPED: no Chrome, Chromium, Edge or Brave found` with the paths searched and exits 0. After the last scenario has passed it prints `e2e: ok`. `NOA_WEB_PREVIEW_E2E_ROOTS`, read by this test only, replaces the search roots, so the skip itself can be checked. A browser that is there but does not start is a failure. It runs the real `web-preview-control` binary against a local HTTP server written in the test, with state and runtime directories made with `tempfile`; what the command line does not offer (`Attach`, `Freeze`, `Resize`) goes over the library's `Client` and `Link`.
  3. Scenarios, all at the one device scale: load and title; click by selector and by point, on `wide.html` too (`pageScaleFactor` below 1); `日本語` typed into a field; a console error with its line; a failed request with its cause; a `Set-Cookie` value that appears in no output, and neither does the value of `console.log(Object.assign([1], {Authorization: …}))` nor of `console.log("Cookie:", …)`; a screenshot of twice the viewport, and one of a full page of 1200×10000 whose lowest element is drawn; a live frame of 390×844 at the mobile preset and of the new size after a `Resize`; an element pick with selector and box, also inside an iframe of another site (`127.0.0.1` and `localhost`), where the picture shows the element at that box; `file:///etc/hosts` refused by `open`, by a link and in an iframe; a page file inside a worktree made with `git init` in a `tempfile` directory opens, and a page file under `--repo` is refused where that is such a directory without `.git`, one with an empty `.git` directory, or `/`; `inline.html` over HTTP, with a worktree and with a directory without `.git` as `--repo`: its `data:` and `blob:` images, `data:` style sheet, `blob:` worker, and `data:`, `blob:`, `srcdoc` and sandboxed frames work, and a click on its link to a `blob:` page ends at `about:blank` with the reason in `status`; a console message from an iframe of another site inside an iframe of another site; a popup that does not stop the frames; at least three frames and the final state of an animation over an attached connection; the e2e rows of the two tables above; the four endings: `close`, SIGKILL of the host, SIGKILL of the guard, and SIGKILL of both, each with no process of the group and no profile left within 10 s, after SIGKILL of both no process within 180 s (J4) and no profile after the next start.
  4. Bundle and start the widget from Noa's View menu and from the palette (J7).
  5. `docs/FEATURES.md`: one entry beside Repo Browser. `docs/SKILLS.md`: one table row for `noa-web-preview`, and Web Preview in the opening list. Delete this plan.
- **The report says**: no text was ever sent to a real pane; only empty input lines were seen on real ones (3.7).
- **Acceptance**:
  - `cargo test --manifest-path $M --locked`
  - `ran-ui ui::preview 92`, `ran-ui ui::toolbar 20`, `ran-ui ui::tests 49`, `ran session:: 208`, `ran wire:: 8`, `ran feedback::send 60`, `ran browser:: 34`, `cargo test --manifest-path $M --locked --test guard`
  - `cargo test --manifest-path $M --locked --test e2e | tee "$TMPDIR/wp-e2e.log"; grep -q '^e2e: ok' "$TMPDIR/wp-e2e.log"` on a machine with a browser
  - `NOA_WEB_PREVIEW_E2E_ROOTS=/nonexistent cargo test --manifest-path $M --locked --test e2e | grep -q 'e2e: SKIPPED'`
  - `python3 -I -B scripts/check-widget-registration.py`
  - `NOA_PGO=0 scripts/bundle-macos.sh debug && test -x "${CARGO_TARGET_DIR:-target}/debug/Noa.app/Contents/Helpers/web-preview-control" && test -x "${CARGO_TARGET_DIR:-target}/debug/Noa.app/Contents/Helpers/Noa Web Preview"`
  - `scripts/verify.sh --full`
  - `git diff --quiet "$(git merge-base HEAD main)" -- Cargo.toml Cargo.lock vendor .github scripts/release.sh AGENTS.md ':(glob)widgets/*/Cargo.lock' ':!widgets/web-preview/Cargo.lock'`
  - `test ! -e docs/specs/web-preview.md && ! git grep -q 'specs/web-preview'`

## 4. AC coverage

| AC | Units merged | Units open | Automatic check | Only a person can confirm |
|---|---|---|---|---|
| AC1 Launch and registration | wp-foundation | wp-join | Registration checker, `noa-app` tests, bundle contents | The window opens from the View menu and the palette on the focused worktree |
| AC2 Browser session | wp-foundation, wp-browser | wp-session (session, scale flag), wp-preview (cards), wp-marks (J14), wp-input (J9, J10), wp-join (J4) | `policy::`, `paths::`, `browser::`, `session::`, `tests/guard.rs`, e2e process cleanup, crash reasons, `file:` refusals, page-made content and the return to `about:blank` | The wording of the failure cards |
| AC3 Preview | wp-foundation (`outbox`) | wp-session (scale, live frames, `Resize`), wp-preview (pointer, custom size), wp-marks (J5), wp-input (J8, J10, J15, J16), wp-join (J7) | `ui::geometry`, `ui::preview` with random sequences, `ui::toolbar` with two windows, `outbox::`, `session::`, e2e clicks, frames, sizes and navigation | The picture is sharp, in place and fluid; resizing, moving between displays of different scale; menus over the page; IME with a real input method |
| AC4 Debugging | wp-foundation (`redact`), wp-feedback | wp-session (console secrets), wp-join (J3) | `redact::`, `session::`, `ui::debug`, e2e console, failed request, cookie and logged secrets | The tables are easy to read |
| AC5 Design feedback | wp-feedback | wp-session (freeze, iframes at scale 2), wp-preview (picking, J13), wp-send (J12), wp-marks (J1, J2, J6, J11), wp-join (e2e) | `feedback::`, `ui::feedback`, `session::` (freeze), the live program of 3.3, e2e element pick | A prompt sent to real claude, codex and agy panes, with and without a draft; the look of the marks |
| AC6 Agents from the shell | wp-control | wp-join | `tests/control_cli.rs`, `service::`, skill installation test, e2e through the CLI | An agent follows the skill |
| AC7 Tests | all four | all six | All of the above without Chrome; `tests/e2e.rs` with it | |
| AC8 Gate | wp-foundation | wp-join | `scripts/verify.sh --full` | |

What would prove the plan wrong, cheapest first: the live program of 3.3 still finds a wrong pick at the one scale (the flag alone, added to a copy of `9a2c46e9`, gave 30 of 30 right); the random test of 3.5 finds a sequence in which the toolkit loses a capture without a release, without hiding the area and without another widget taking the pointer (row 14 then still releases, but the cause needs a name); an input that the host neither sends nor counts as given up (J10: every answer to an `Input` without a call to Chrome is one of the ends in 1.8); the layer is not visible above wgpu's (J7, by eye); a codex or agy placeholder is not faint (sending is refused and copying remains, see question 4).

## 5. Open questions

The units follow the default. None blocks a start.

| # | Question | Default |
|---|---|---|
| 1 | Should logins survive a session? | No. The profile is deleted, so no cookie stays on disk. A kept profile would be a later, explicit choice |
| 2 | How long may a session without a widget live? | 15 minutes after the last CLI request |
| 3 | Is a `CALayer` above the noa-gpui surface acceptable? | Yes, inside `ui/surface.rs` only. It is the one way to show live frames within the agreed dependencies |
| 4 | What if an agent has reported nothing yet, or its input line cannot be read with certainty? | Refuse with the reason. The person can copy the prompt |
| 5 | Press Enter after pasting the prompt? | Yes, as Repo Browser does. The person has read the prompt and pressed 送信 |
| 6 | Popups | Closed and listed with their URL. Not opened in place, since that would lose the page's state |
| 7 | JavaScript dialogs | Dismissed and listed. An unanswered dialog would block the page and every agent command |
| 8 | Where does the notice of a skipped end-to-end test show? | In the test's own output and `.verify/web-preview.log`. `scripts/verify.sh` prints no extra line, because only the registration there was agreed |
| 9 | Does the CI runner have Chrome? | Not assumed. With a browser the end-to-end test runs there; without one it says so |
| 10 | Several tabs or sessions in one worktree | One page per worktree |
| 11 | May the CLI send feedback to a pane? | No. `feedback list --prompt` prints it; sending stays the person's press in the widget |
| 12 | What if Claude Code's mode row names no vim mode? | It is taken for one without vim, and the prompt is pasted. How it draws vim's NORMAL mode was not seen; any name but `INSERT` is refused |

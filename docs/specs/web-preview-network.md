# Web Preview: the body of an answer and the connection

The list of requests says that one failed, not why: the reason is in the body of its
answer. And what a page shows while it waits, or without a network, is over too soon
to be looked at on a development machine. The Web Preview reads the body of an answer
and imitates a slow or missing connection.

## Flow

1. The person opens デバッグ → ネットワーク, chooses a request and turns its detail from
   概要 to 応答の本文. An agent runs `web-preview-control response SEQ` with the number
   that `network` lists.
2. The person chooses 低速 4G, 3G or オフライン beside the filter; an agent runs
   `web-preview-control connection slow-4g|3g|offline`. The status line says that it is
   imitated, whatever else is open.
3. They use the page, and set 通常の回線 or `connection online` again.

## Contract

- A body is read from the browser when it is asked for. The session keeps none, and
  none is written to a file.
- The first 65,536 characters are shown (`cut`). A body that is not UTF-8 text or that
  the browser cannot decode is not shown, only its size and type (`text: false`).
- The browser drops a body when its page is left. That, a redirect and a request
  without an answer are `not_found`; an answer that has not begun is `conflict`.
- A page that looks only at the status never takes the body, and its request does not
  finish. What has arrived is shown then, and marked (`finished: false`).
- A connection belongs to a tab. It holds for its frames, for the popups it opens and
  after a restart of the browser. A new tab starts online. While it was never changed,
  the browser is told nothing.
- slow-4g waits 562.5 ms and loads 180,000 bytes a second, 3g 2,000 ms and 50,000: the
  presets of Chrome's DevTools.
- The connection is not changed while a page is frozen for annotations or steps are
  replayed (`conflict`). A body can be read meanwhile.
- What the page wrote is printed only under `page`.

## Privacy

Before a body leaves the session, values under names such as `token`, `password` or
`session` become `[非表示]`, in JSON, forms, attributes and scripts, and so do bearer
and JSON Web Tokens and the parameters of addresses (`redacted`). It goes by the name:
a secret under a harmless name, and personal data, stay as they are. What the page
sent, such as an entered password, is not read at all.

## Limits

- The browser's cache still answers without a network. Requests of workers go on
  as before.
- Steps, annotations and prompts do not say which connection they were made with.
- While its page has not taken it, only a body in UTF-8 can be shown.

## Evidence

| Criterion | Test |
|---|---|
| The body of a failed answer is read, also in a frame of another site, unread by its page and beside a frozen page | e2e: the body of an answer is read without its secrets |
| Its secrets are hidden and it is cut | the same; `redact`: a body hides the values that its names call secret |
| No connection reaches the page, its frames, a load and a restarted browser, and ends again | e2e: a slow or missing connection holds for all of a tab |
| A slow connection holds for the page and its popup, not for a new tab | the same |
| A refused change leaves the last connection | `session::page`: a refused connection leaves the last one |
| A late answer is not shown for another request or tab | `ui`: a body is asked for once |
| Each state of the panel, and a low window | `ui::debug` |

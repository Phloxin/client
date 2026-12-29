# What the shell pages and the native side say to each other

Two pages: the activity page (`activity_shell` in `src/shell.rs`), which runs a bundle, and the video page
(`youtube_shell`), which plays a chat's YouTube video. Both are one document with nothing to fetch but the
YouTube embed and pictures. Both talk through the one object in `host.js`:

- `host.post(json, bytes)`: page to native. `json` is a string, `bytes` a `Uint8Array` or `undefined`. The array
  can be a view into a larger buffer: only its own range is the message.
- `host.onMessage(fn)`: native to page. `fn(json, bytes)`, the same two parts. `bytes` is a `Uint8Array`.

`host.js` is over `window.pylonHost`, which the web helper (`native/web`) gives to the main frame of a page at the
shell origin and to no other frame.

Messages keep their order in each direction. The page listens from the end of its script. The first message a
page posts comes after that, so the native side sends nothing before it.

## Page to native

`{ "from": "bundle" | "shell", "message": ... }`

`from` is written by the page, never by the bundle.

The page hands over nothing the native side could not read or take: a message with no JSON form or with half of a
surrogate pair in its text, an `export` of more than 8 MiB, and an `action` or `input` of more than 64 KiB (the
UTF-8 JSON, envelope included, and the bytes beside it together). It answers such an `action` (`rejected`, reason
`too_large` for its size and `invalid` otherwise) and such an `export` (`export_failed`) itself when they have an
`id`, and drops the rest.

### `from: "bundle"`

What the bundle posted, unchecked. It can be anything that has a JSON form, or have no `message` at all. It goes to
`read_ui_message` as `RawUiMessage { json: message, bytes }` with the capabilities of the bundle. When the JSON does
not parse, the message is dropped; `unreadable_action` finds the `id` to answer if it was an `action`.

| `message.type` | Fields | Bytes | The native side |
|---|---|---|---|
| `ready` | | | attaches to the room, then sends `init` and what follows it. Again after a reload: whatever the last instance said (`status`) is void |
| `action` | `id`, `data` | | sends the action; answers `ok` or `rejected` with this `id`, also when `read_ui_message` refused it (`ActionRefused`, reason `invalid`) |
| `input` | | the datagram | sends it, no answer |
| `status` | `busy` | | keeps it for the question before leaving |
| `fullscreen` | `on` | | for a bundle with the `player` capability only: `read_ui_message` does not check that. Answers with `fullscreen` once it has happened |
| `player` | `op: "describe"`, `id`, `videoId` | | looks the video up; answers `player` / `described` with this `id`. No other `player` op comes here |
| `export` | `op`, `id`, `name` | the PNG | saves or shares it; answers `export` with this `id`, also when it was refused |
| `sound` | `name` | | plays it if the page is on screen, no answer |

When a bundle's `data` for `input` or `export` was not a `Uint8Array`, there are no bytes and the check fails.

### `from: "shell"`

The page's own words. Checked for nothing but their shape.

| `message.type` | Fields | Page | When |
|---|---|---|---|
| `audible` | `on` | activity | the player starts or stops playing something that can be heard; false until the first |
| `volume` | `volume` (0 to 100), `muted` | activity | the viewer chose another volume. To keep, and to start the next page with |
| `captions` | `on` | activity | the viewer turned subtitles on or off. To keep, the same way |
| `state` | `state`: `loading`, `playing`, `paused`, `buffering`, `cued`, `ended` | video | the state changed |
| `error` | `code` | both | the embed's `onError`: 2, 5, 100, 101, 150, 153. `null` if it was no number. The activity page has told its bundle already |

## Native to page

`{ "to": "bundle" | "shell", "message": ... }`. Only the activity page takes any.

### `to: "bundle"`

Handed to the bundle as it is, the bytes as its `data`.

| `message.type` | Fields | Bytes | When |
|---|---|---|---|
| `init` | `you`, `creator`, `clients: [{ id, name, avatar }]`, `clockOffsetMs` | | first after each `ready`, once `you` is known. The page adds the player's `ready` itself |
| `theme` | `vars`: every name of `THEME_VARS` | | after `init`, and when the theme or the font changes. The bundle shows nothing before it. The page takes it for its own background too |
| `state` | `kind`: `snapshot` or `delta`, `generation` | the payload | after `init`, the whole log, then as it comes |
| `volatile` | | the payload | after `init`, as it comes |
| `clients` | `clients` | | when who is in the room, or a name or avatar, changes |
| `connection` | `state`: `joined` or `reconnecting` | | after `init`, and when it changes |
| `closed` | `reason` or `null` | | the room is over |
| `ok` | `id`, `generation` | | an action was applied |
| `rejected` | `id`, `reason` | | it was not: the server's reason, `not_connected`, `too_large` or `invalid` |
| `export` | `id`, `ok`, `error` when not ok | | `error` is `ExportError::as_str` |
| `player` | `event: "described"`, `id`, `title` or `null`, `playable` | | the answer to `describe` |
| `fullscreen` | `on` | | the page went fullscreen or left it, whoever asked |

### `to: "shell"`

| `message.type` | Fields | When |
|---|---|---|
| `active` | `active` | false once the room is closed or cannot be joined: the player stops and hides, and no `load`, `play` or `seek` of the bundle's is obeyed. A page starts as active |

## What the pages need from the browser

- The page is loaded from the shell origin over http or https, so that the embed gets a `Referer`: YouTube
  refuses to play without one (error 153).
- Its policy (`Content-Security-Policy` in each page) lets it frame the YouTube embed only, and fetch nothing. The
  bundle's document inherits it. A binding that needs a connection of its own has to add it there.
- `navigator.language` picks the subtitles' language.
- A video starts with no click in the page.

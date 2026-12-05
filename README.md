# rmail

A fast reader for large `.mbox` files, such as the Gmail exports from Google Takeout.
It is read-only: it never sends mail, never changes the file and never connects anywhere.

Written in Rust with [Slint](https://slint.dev). Rendering is done on the CPU, no GPU needed.

The user interface is in English and Greek. It follows the system language, or the choice in Settings.

## Features

- **Large files.** The mailbox is memory-mapped rather than loaded whole, and a message is only parsed when you open it.
- **Inbox, Sent, All.** Messages are sorted by their Gmail labels (`X-Gmail-Labels`), newest first.
- **Search** in sender, recipient, subject and labels.
- **Greek text.** Old messages in Windows-1253 are recovered, even when they declare Latin-1 or no charset at all.
- **HTML messages.**
  - In the app they show as formatted text: bold, italics, lists, quotes and links.
  - **View in browser** shows the message exactly as the sender wrote it, inline images included.
  - In the browser, remote images (and so tracking pixels) and scripts are blocked.
- **Attachments.**
  - A click opens one in its default program. A right click offers **Save…**.
  - Executables (`.exe`, `.bat`, `.js`, `.msi`, …) are never opened from a mail, only saved.
  - On Windows, opened files carry the Mark of the Web, so Office opens them in Protected View.
- **Links** open in your own browser.
- **Theme**: follow the system, light or dark.
- **Settings** (cog button): separate font sizes for the message text and the message list, the language, and an About page.
- **Remembers** the last file opened and opens it again at the next start.

## Download

Every [release](../../releases) has ready-to-run builds:

| System | File |
|---|---|
| Windows x86_64 | `rmail-x86_64-pc-windows-msvc.zip` (`rmail.exe`) |
| Linux x86_64 | `rmail-x86_64-unknown-linux-gnu.tar.gz` |
| macOS Apple silicon | `rmail-aarch64-apple-darwin.zip` (`rmail.app`) |
| macOS Intel | `rmail-x86_64-apple-darwin.zip` (`rmail.app`) |

The macOS app is not signed: the first time, open it with right click › Open.

## Usage

1. Export your Gmail from [Google Takeout](https://takeout.google.com) (MBOX format).
2. Start rmail and press **Open file…**, or give the file on the command line:

   ```
   rmail path/to/file.mbox
   ```

Settings (theme, font sizes, language, last file) are kept as small text files in:

| System | Folder |
|---|---|
| Windows | `%APPDATA%\rmail\` |
| macOS | `~/Library/Application Support/rmail/` |
| Linux | `$XDG_CONFIG_HOME/rmail/` or `~/.config/rmail/` |

Attachments you open are written to the temporary folder (`%TEMP%\rmail\` on Windows).

## Building

Needs [Rust](https://rustup.rs) (stable, edition 2024).

```
cargo build --release
```

The program is `target/release/rmail`. On Linux, also install:

```
sudo apt-get install pkg-config libfontconfig1-dev libxkbcommon-dev
```

## Development

```
cargo test
```

A few tests only run when asked (`--ignored`):

- **Check a real mailbox:** reads every message and reports charset and HTML conversion problems.

  ```
  RMAIL_MBOX=path/to/file.mbox cargo test --release real_mailbox -- --ignored --nocapture
  ```

- **Screenshot without a display**, with the same renderer. Writes `screenshot.png`.

  ```
  RMAIL_MBOX=path RMAIL_PICK=3 RMAIL_VIEW=0 RMAIL_DARK=1 RMAIL_SETTINGS=1 RMAIL_LANG=2 \
    cargo test --release screenshot::screenshot -- --ignored --exact
  ```

  | Variable | Effect |
  |---|---|
  | `RMAIL_PICK=n` | opens the n-th message of the list |
  | `RMAIL_VIEW=0\|1\|2` | Inbox, Sent or All |
  | `RMAIL_DARK=1` | dark theme |
  | `RMAIL_SETTINGS=0\|1` | opens the settings on the Appearance or About tab |
  | `RMAIL_LANG=1|2` | Greek or English |
  | `RMAIL_SHOT=file.png` | another output file |

- **Icons.** Rebuilds `ui/icon.png`, `ui/icon.ico` and `ui/icon.icns` from the app's logo (`Logo` in `ui/app.slint`):

  ```
  cargo test --release icon -- --ignored
  ```

### Layout

| File | Contents |
|---|---|
| `src/mail.rs` | mbox reading, charsets, HTML to text |
| `src/main.rs` | the app: state, settings, window, attachments |
| `ui/app.slint` | the whole user interface, texts in English |
| `translations/el/LC_MESSAGES/rmail.po` | the Greek translation, built into the program |
| `build.rs` | compiles the UI; the `.exe` icon on Windows |
| `.github/workflows/build.yml` | builds and packages for Windows, Linux and macOS; publishes releases |

### Translations

UI texts are written in English inside `@tr("…")` in `ui/app.slint`; texts the Rust code shows come from the `Tr` global there.
A new text needs its Greek line in `translations/el/LC_MESSAGES/rmail.po`, or it shows in English.
Another language is another folder, e.g. `translations/de/LC_MESSAGES/rmail.po`, plus an entry in the language list.

### Releasing

Push a tag starting with `v`. The workflow builds all four targets and attaches them to a GitHub release:

```
git tag v0.1.0
git push origin v0.1.0
```

## Libraries

| Library | Used for | License |
|---|---|---|
| [Slint](https://slint.dev) | user interface | GPL-3.0 / Royalty-free / Commercial |
| [mail-parser](https://crates.io/crates/mail-parser) | parsing messages | Apache-2.0 or MIT |
| [html2text](https://crates.io/crates/html2text) | HTML to text | MIT |
| [encoding_rs](https://crates.io/crates/encoding_rs) | character sets | (Apache-2.0 or MIT) and BSD-3-Clause |
| [memmap2](https://crates.io/crates/memmap2) | memory-mapped file | MIT or Apache-2.0 |
| [memchr](https://crates.io/crates/memchr) | fast byte search | Unlicense or MIT |
| [rfd](https://crates.io/crates/rfd) | file dialogs | MIT |
| [webbrowser](https://crates.io/crates/webbrowser) | opening links | MIT or Apache-2.0 |
| [base64](https://crates.io/crates/base64) | inline images | MIT or Apache-2.0 |

Slint is used under the GPL-3.0, the same license as the app. The About page also shows the "#MadeWithSlint" badge.

## Authors

Ted Lazaros

## License

rmail is licensed under the [GNU General Public License v3.0](LICENSE) (GPL-3.0-only).
You may use, change and share it. Anyone who distributes the app, or a changed version of it,
must also offer its source code under the same license.

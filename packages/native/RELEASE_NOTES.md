vtype desktop 0.2.0: voice input into any app on Windows, macOS and Linux. It needs Google Chrome:
it starts Chrome in a profile of its own and uses Chrome's speech recognition, so what you say is
sent to Google by Chrome. The browser extension is not needed. This program itself sends nothing
over the network.

How to install it and use it the first time:
https://github.com/ishizakahiroshi/vtype#desktop

What's new in 0.2.0:

- Windows: the hidden speech page no longer opens the settings page when it gets the focus, for
  example when you close another window ([#4](https://github.com/ishizakahiroshi/vtype/issues/4)).
- Japanese text no longer comes with a space between every word, as some recognition results do
  ("音声 入力 テスト" is typed as "音声入力テスト"). On by default; "Remove unneeded spaces in
  Japanese" on the settings page switches it off ([#5](https://github.com/ishizakahiroshi/vtype/issues/5)).
- Windows: "Auto" now pastes the text instead of typing it key by key, so a Japanese IME that is
  on no longer turns it into kana. What vtype puts on the clipboard for this, and what it puts
  back afterwards, is kept out of the clipboard history (Win+V) and the cloud clipboard.
- Terminals: on Windows and Linux, vtype pastes with the terminal's own shortcut (Ctrl+Shift+V,
  or Shift+Insert in mintty). On every system, text with a line break is no longer put into a
  terminal, where a line break can run the command line; "Line breaks into terminals" on the
  settings page allows it again.
- Linux (X11): the floating mic no longer has black corners when no compositor is running,
  terminals count as text fields even when they do not say so, and the off-screen speech window
  stays off the taskbar and no longer opens the settings page.
- Settings changed elsewhere while the settings page is open (a template from the floating mic,
  the mode from the tray) are no longer undone by the next save, and a settings file vtype cannot
  read is moved aside instead of being saved over.
- Words that could be neither typed nor copied are kept above the mic, or vtype asks you to say
  them again; a send pressed during a recording no longer fires in a later one.
- Security hardening: the pages vtype serves on 127.0.0.1 answer only the Chrome window it
  opened, typing stops when the focus moves to another field, control characters are dropped
  before typing, and the settings file can be read only by your own user account.

| File | For |
|---|---|
| `vtype-0.2.0-windows-x64.zip` | Windows 10 / 11 (x64). Unzip it and double-click `vtype.exe`. The first-run screen asks whether to start it with Windows (ticked by default); `vtype install` does the same from the command line |
| `vtype-0.2.0.msix` | The Microsoft Store package (unsigned; the Store signs it) |
| `vtype-0.2.0-macos-universal.tar.gz` | macOS (Apple silicon and Intel). The Homebrew formula uses it |
| `vtype_0.2.0_amd64.deb` | Debian / Ubuntu (x64). Starts with the desktop session for every user; each user can switch that off on the first-run screen or the settings page |
| `vtype-0.2.0-linux-x64.tar.gz` | Other Linux distributions (x64). The first-run screen asks whether to start it with the session (ticked by default); `vtype install` does the same from the command line |
| `vtype.rb` | The Homebrew formula for this release |
| `THIRD_PARTY_NOTICES.txt` | Licences of the open-source crates inside |
| `SHA256SUMS.txt` | Checksums of the files above, except `vtype.rb` (which carries the macOS checksum itself) |

On GNOME, `vtype install` also adds Ctrl+Alt+Space as a GNOME shortcut; the first-run screen does
not.

The macOS and Linux versions are built and tested automatically (CI), but the author has not run
them on a real Mac or Linux machine. If something does not work there, please open an issue:
https://github.com/ishizakahiroshi/vtype/issues

The binaries are not signed: Windows SmartScreen and macOS may ask you to confirm the first time.
On macOS, allow vtype under System Settings > Privacy & Security > Accessibility.

Changes: see [CHANGELOG.md](https://github.com/ishizakahiroshi/vtype/blob/main/CHANGELOG.md).

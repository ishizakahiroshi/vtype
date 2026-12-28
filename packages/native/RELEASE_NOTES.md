vtype desktop 0.3.0: voice input into any app on Windows, macOS and Linux. It needs Google Chrome:
it starts Chrome in a profile of its own and uses Chrome's speech recognition, so what you say is
sent to Google by Chrome. The browser extension is not needed. This program itself sends nothing
over the network.

How to install it and use it the first time:
https://github.com/ishizakahiroshi/vtype#desktop

What's new in 0.3.0:

- Windows keeps vtype in the tray. Opening vtype again no longer opens settings. Choose
  **Open settings** from the tray menu and close that window with **×** to keep dictating.
  Choose **Quit vtype** to exit.
- Right-click the mic or the tray icon on Windows and choose **Mic size**. Try **150%**, return
  to **100% (default)**, or choose **Custom size…** to use the slider or enter 50% to 500%.
- Press the mic or shortcut again to cancel a start while waiting for permission. If you retry
  after a slow launch, the older speech window closes when it connects. If you restart dictation
  immediately after stopping, the new recording waits for the previous one to finish.
- Changes in settings are saved in order, including when you resize the mic from the tray.
  The page lets you know if a change could not be saved.
- Words are no longer lost when you move to another field just as they go in. When none of them went
  in, they wait in the bubble above the floating mic, with "Copy" and "Insert". When a part of them
  is in the first field already, typing stops there, as before.
- Settings page: saving one thing no longer empties what you typed elsewhere on the page, and saving
  works again when your templates add up to more than 64 KB.
- On Windows, vtype marks restored clipboard contents to stay out of clipboard history (Win+V)
  and the cloud clipboard. If you copy something else during a paste, vtype keeps the new copy.
  If the previous clipboard cannot be saved safely, the words wait above the visible mic.
  If restoring the clipboard fails after a paste, check the text field before trying again.
- macOS: typing no longer stops halfway in a field that grows as text goes in, such as a chat box
  starting its second line.
- Linux (X11): "Line breaks into terminals" now also covers terminals that do not say that they are
  one, such as kitty, Alacritty and xterm.
- Linux (Wayland, where `ydotool` types): with "Line breaks into terminals" off, which is the
  default, text with line breaks is typed only when the desktop says that the cursor is in a text
  field. Otherwise it is left on the clipboard for you to paste, because in a terminal a line break
  runs the command line. The words no longer appear in the list of running programs, and a backslash
  in a template is typed as it is.
- Security: on Linux, another user of the same computer can no longer open vtype's speech page in
  Chrome's place. vtype does not start where the system gives no home folder, instead of keeping its
  settings in the folder it was started in. Two libraries are updated with their security fixes
  (serde_json, rustix).
- Screen readers: vtype's windows say which language they are in, and their text boxes have names.

If you use Linux, please update: the speech page fix above matters on a computer that others use too.

| File | For |
|---|---|
| `vtype-0.3.0-windows-x64.zip` | Windows 10 / 11 (x64). Unzip it and double-click `vtype.exe`. The first-run screen asks whether to start it with Windows (ticked by default); `vtype install` does the same from the command line |
| `vtype-0.3.0.msix` | The Microsoft Store package (unsigned; the Store signs it) |
| `vtype-0.3.0-macos-universal.tar.gz` | macOS (Apple silicon and Intel). The Homebrew formula uses it |
| `vtype_0.3.0_amd64.deb` | Debian / Ubuntu (x64). Starts with the desktop session for every user; each user can switch that off on the first-run screen or the settings page |
| `vtype-0.3.0-linux-x64.tar.gz` | Other Linux distributions (x64). The first-run screen asks whether to start it with the session (ticked by default); `vtype install` does the same from the command line |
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

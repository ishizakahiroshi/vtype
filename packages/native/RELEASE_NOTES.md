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
- Sending waits for the final words and a fresh check that the original field still has focus.
  A cancelled, incomplete or failed insertion does not send the draft.
- Changes in settings are saved in order, including when you resize the mic from the tray.
  The page confirms the saved setting and lets you know if a change could not be saved.
- With the floating mic visible, words that vtype finishes recognizing while no text field is
  selected wait above the mic. If vtype detects a switch to another ordinary text field, it does
  not type into the new field. Only words still to be entered wait in the bubble. This also works
  when vtype identifies the original field after recording starts. Choose
  **Copy** or click the right field and choose **Insert**. If insertion stops partway through and
  **Copy full text** appears, check the field and paste only the missing part so already entered
  words are not repeated.
- Words left for manual paste during one recording are grouped together. When you stop,
  vtype prompts you once. Check what is already in the field before pasting.
- Saving a selected passage reads the OS selection directly on Windows, macOS and Linux (X11),
  without using the clipboard for registration. If vtype cannot verify the selection, add it under
  Templates in Settings instead.
- Settings page: saving one thing no longer empties what you typed elsewhere on the page, and saving
  works again when your templates add up to more than 64 KB.
- On Windows, vtype marks restored clipboard contents to stay out of clipboard history (Win+V)
  and the cloud clipboard. If you copy something else during a paste, vtype keeps the new copy.
  If the previous clipboard cannot be saved safely, the words wait above the visible mic.
  If restoring the clipboard fails after a paste, check the text field before trying again.
- macOS: typing no longer stops halfway in a field that grows as text goes in, such as a chat box
  starting its second line.
- On Linux, first-run tips and the buttons for kept words have room for their labels.
  On X11, the hidden Chrome window no longer stays in front of the field when you start dictation.
  "Line breaks into terminals" now also covers terminals that do not say that they are one,
  such as kitty, Alacritty and xterm.
- On Wayland, vtype checks the field again after a permission prompt and stops if the field
  changed or cannot be confirmed. When `ydotool` cannot safely type multiline text, vtype
  offers manual paste only when it can protect the clipboard. Dictated words no longer appear
  in the list of running programs, and a backslash in a template is typed as it is.
- On Linux, another user of the same computer can no longer open vtype's speech page in
  Chrome's place. If the system provides no home folder, vtype stops before saving any settings.
  The updates to serde_json, rustix, glib and zbus include security and reliability fixes.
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

In an isolated Linux X11 session, vtype completed first-run setup and entered Japanese text
recognized by Chrome from a test recording. On Wayland, the checks covered startup, shutdown
and keeping the selected mode after a restart. We haven't run this version on a Mac.
Please [let us know](https://github.com/ishizakahiroshi/vtype/issues) how it works with your
microphone and the apps you use.

The binaries are not signed: Windows SmartScreen and macOS may ask you to confirm the first time.
On macOS, allow vtype under System Settings > Privacy & Security > Accessibility.

Changes: see [CHANGELOG.md](https://github.com/ishizakahiroshi/vtype/blob/main/CHANGELOG.md).

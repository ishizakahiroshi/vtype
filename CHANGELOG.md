# Changelog

All notable changes to this project are documented in this file.

The format follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and the project uses
[semantic versioning](https://semver.org/spec/v2.0.0.html). The browser extension and the desktop
app have version numbers of their own:

- the extension: `## [X.Y.Z]`. The version in `packages/extension/manifest.json` is the single
  source of the number; everything else derives from it. Releasing turns `## [Unreleased]` into
  `## [X.Y.Z] - YYYY-MM-DD` and opens a fresh `## [Unreleased]` above it.
- the desktop app: `## Desktop app X.Y.Z`, from 0.3.0 on. The number comes from
  `packages/native/Cargo.toml`, and the tag is `native-vX.Y.Z`.

## [Unreleased]

### Added

- In a text field, Ctrl+Alt+Shift+V focuses the extension's mic. Use Enter or Space to start
  or stop recording and Tab to reach the controls, including recovery of words left in the panel.

### Fixed

- Recording stays tied to the original field. Losing the field stops recording, and a different
  form no longer inherits its words. A rejected write blocks submission.
- Short utterances have time to finish after stopping. A withdrawn preview restores selected
  text, and repeated previews in a rich text editor no longer accumulate.
- The panel fits narrow windows and respects disabled groups of fields. Settings show the
  actual recording trigger after a failed save, and invalid replacement tables stay editable
  without overwriting saved entries. Microphone errors distinguish missing or busy devices.

## [0.2.0] - 2026-12-26

The browser extension 0.2.0. The entries about the desktop app here came out before this, in the
desktop app's own 0.1.0 and 0.2.0; what is new in its 0.3.0 has a section of its own below.

### Added

- Input modes: normal, English (recognition in en-US) and katakana (recognised text turned into
  full-width katakana with a dictionary shipped in the package). The mode stays until changed,
  also across restarts. A replacement table ("write B for A") applies after recognition. The
  conversion lives in `vtype-core`, so the extension and the desktop app share it.
- vtype desktop (`packages/native`): 0.1.0 published on 2026-09-24 on GitHub Releases (tag
  `native-v0.1.0`), npm (`@ishizakahiroshi/vtype`) and Homebrew (`ishizakahiroshi/tap/vtype`);
  0.2.0 (tag `native-v0.2.0`, 2026-12-18) ships the desktop changes since then, listed in
  [its release notes](https://github.com/ishizakahiroshi/vtype/releases/tag/native-v0.2.0). It is on
  the Microsoft Store for Windows too. One Rust program for Windows, macOS and Linux for voice input
  into any app, without the extension. It starts Google Chrome
  (which must be installed) in a profile of its own, off screen, on a speech page it serves on
  127.0.0.1, and types what Chrome recognises into the app in front. Before the first recording it
  asks for consent in a small Chrome window, then allows the microphone in that profile itself.
  Its own settings page (`vtype settings`) edits the shortcut, the input mode, the replacement
  table and how text is typed. A global shortcut
  (Ctrl+Alt+Space; Control+Option+V on macOS), a tray or menu bar icon, a floating mic icon, the
  in-progress text above it, commands (`vtype toggle` / `start` / `stop` / `mode` / `status`) for
  launchers and AutoHotkey, no typing into password fields, and an experimental mic beside the
  text field in use (Windows and macOS, off by default). On Linux: X11 through XTest, Wayland
  through the remote desktop portal, then `ydotool`, then the clipboard.
- Running `vtype` with no arguments starts the desktop app on every system, not only in the
  Microsoft Store build, so double-clicking `vtype.exe` from the zip starts it. When it is already
  running, it opens the settings page instead.
- Buttons at the corners of the desktop app's floating mic: templates (top left), the input mode
  (top right; each press goes to the next of normal, English and katakana), send (bottom right;
  presses Enter, or Ctrl+Enter / ⌘+Enter as chosen on the settings page, in the app in front) and
  clear the text field (bottom left; only when the system says the cursor is in a text field). The
  button under the pointer lights up, and resting the pointer on the mic or a button for a moment
  says what it does. While recording, the middle of the mic turns into ■, and ripples spread around
  it while you speak.
- The floating mic's size, from 50% to 500%: hold Ctrl and turn the mouse wheel over it (⌘ works
  too on macOS), or use the slider on the settings page.
- "Stop after you finish speaking" on the desktop app's settings page: the recording stops by
  itself once no new words have come for 1 to 10 seconds (3 by default; Off never stops it).
  Silence before you start speaking does not count, and stopping sends nothing.
- On Windows, with the experimental mic beside text fields turned on and set to "when the cursor
  enters a field", the floating mic itself comes to the text field: next to where you clicked, or
  to the field Tab moved to, clear of the text and the IME's candidates. Chrome's fields count too
  ("Also in Chrome's fields"; clear it if the extension is installed as well). About 0.7 seconds
  after the cursor leaves the text fields, the mic goes back to the bottom-right corner of the
  screen the pointer is on, but not while recording or while the pointer is on it. Its saved
  position is not changed.
- "The mic does not come to this app's text fields" in the floating mic's right-click menu and the
  tray menu (Windows): it watches the app used last for 10 seconds while you click into one of its
  text fields, then says in a bubble what it found (for example, that the app reports only its
  window, or that no text field was found). "Copy diagnostic info" gets the same, as the kind of
  element, its class name, its position and whether it takes text, never the text in it. It needs
  the mic beside text fields turned on.
- Templates in the desktop app: the button at the top left of the floating mic lists them, and
  choosing one puts it into the app in front. Each row has ✏ and ✕ at its right end: ✏ opens that
  template on the settings page, ✕ deletes it at once and leaves "Undo" in its row, with the list
  still open. Text selected in another app becomes a template with "Save the selection as a
  template" in the mic's right-click menu. The settings page adds, edits, reorders and deletes them
  (at most 100), and can press the send key right after one goes in.
- Words said in the desktop app while the system says no text field has the focus are not typed
  into whatever is in front: they wait in a bubble above the floating mic, with "Copy", "Insert"
  and ✕, held in memory only (never written to disk) until one of them is pressed. When the system
  cannot tell, when the floating mic is hidden, and on Wayland, words are typed as before.
- Starting the desktop app at sign-in is a choice: the first-run screen has "Start vtype when you
  sign in", ticked by default, and the same checkbox at the top of the desktop settings on the
  settings page switches it later. On the Microsoft Store build, once Windows or a policy has
  switched its startup task, the checkbox is locked and points to Windows Settings > Apps >
  Startup. The `.deb` still starts vtype for every user; each user can switch it off (a
  `Hidden=true` entry in their own `~/.config/autostart`). `vtype install` / `vtype uninstall`
  still do the same from the command line.
- Each time the desktop app starts, a sign-in entry that starts another copy of vtype (moved, or
  installed again elsewhere) is pointed at the copy that is running: the Run key on Windows, the
  LaunchAgent on macOS, `~/.config/autostart/vtype.desktop` on Linux. It adds no entry, and the
  Store build is left alone (its startup task always starts its own copy).
- The settings page has one line and a link about the desktop app, which is a separate app: the
  extension does not talk to it and asks for no new permission.
- "Report a problem" on the settings page and in the desktop app's menu: opens GitHub's issue
  form with the version, OS and browser filled in, and sends nothing itself. A bug report issue
  template goes with it. "Copy diagnostic info" in the desktop app's menu never includes audio or
  transcripts.
- "About vtype" at the end of the settings page, and in the desktop app's tray menu: the version,
  where the voice goes (the words shown before the first recording) with a link to the privacy
  policy, the developer's website, the source, the MIT license and the licenses of the open-source
  software inside. The desktop app opens these links in the usual browser, not in its settings
  window's own Chrome profile.
- Release tooling for the desktop app (nothing is published by it): a workflow that builds all
  three systems on a `native-v*` tag into a draft GitHub Release (zip, universal macOS tar.gz,
  `.deb`, unsigned MSIX, third-party notices, checksums, Homebrew formula), and the npm package
  layout `@ishizakahiroshi/vtype`.

### Changed

- The privacy policy and the store texts describe the desktop app (its own Chrome profile, the
  consent before the first recording) and the new settings. The privacy policy also says what else
  the desktop app keeps or writes: words waiting in a bubble (in memory only), the sign-in entry it
  switches, and the app names in its log.
- The extension shows no mic on fields a site marks for a one-time code
  (`autocomplete="one-time-code"`, also among other words), so that a code from a text message or an
  authenticator app is not read out to the speech recognition service by accident. Fields without
  that mark, and card number fields, are as before.
- The extension shows no mic on fields whose text the site hides as dots with CSS, nor on a
  multi-line or rich text field marked as a password.
- The packaging check accepts `fetch(chrome.runtime.getURL(...))`, which can only read files
  inside the package (the katakana dictionary); every other network call still fails it.

### Fixed

- Japanese text no longer comes with a space between every word ("音声 入力 テスト" is typed as
  "音声入力テスト"; "GitHub の 設定" as "GitHubの設定"), whichever recognition path Chrome used.
  Spaces between words that are not Japanese ("Visual Studio Code"), full-width spaces and line
  breaks stay, and other languages are not touched. On by default; "Remove unneeded spaces in
  Japanese" on the extension's and the desktop app's settings pages switches it off. A replacement
  written with the spaces still matches. `vtype-core` does it in `createSpeechRecognizer`
  (`removeJapaneseSpaces`, default on), so other apps built on it get it too.
- A press on a mic (beside the field or in the panel) starts a recording only when the browser
  reports that mic as fully visible and in place for half a second, and, for a mouse or pen,
  when the pointer moved onto the mic or rested on it for half a second; otherwise the panel
  says why and nothing starts. With the `hover` setting, a mic that only just appeared starts
  once it has been in view long enough. Stopping a recording is not affected. The faint look of
  the mic at rest now comes from its colours instead of transparency.
- Words that arrive while a Japanese IME is converting go into the field in the order they were said
  once it is done.
- A site taken off the extension's excluded list on another device no longer comes back from the copy
  kept on this one.
- The extension passes words to a page only when they come from its own recognition page, not when a
  script in another tab sends them in its name.
- The extension's own pages (settings and microphone permission) say which language they are in, and
  their text boxes have a name, so a screen reader reads them with the right voice and says what each
  box is for.

## Desktop app 0.3.0 - Unreleased

Changes since desktop app 0.2.0. The planned tag is `native-v0.3.0`.

### Changed

- On Windows, opening vtype starts it in the tray or leaves it running if it is already there.
  Choose **Open settings** in the tray menu to change settings. Closing that window with **×**
  leaves dictation available. To exit, choose **Quit vtype**.
- Right-click the floating mic or the tray icon on Windows and choose **Mic size**. Pick a preset,
  use **100% (default)** to reset it, or open **Custom size…** for the slider and number field
  (50% to 500%). You can also use Ctrl+wheel over the mic.
- Words are no longer lost when you move to another field at the moment they go in. When none of
  them went in, they wait in the bubble above the floating mic, with "Copy", "Insert" and ✕, as
  words said outside the text fields do. When a part of them is in the first field already, typing
  stops there as before. Where no mic can show (Wayland, or the mic switched off), the message says
  that typing stopped, as before.
- On Linux (Wayland) where `ydotool` types, with "Line breaks into terminals" off (the default),
  text with line breaks is typed only when the accessibility service says that the cursor is in a
  text field. If safe, vtype can leave it on the clipboard for manual paste. Until now, a
  line break could run the command line in terminals that do not say that they are one (kitty,
  Alacritty, foot and others). Wayland needs AT-SPI to confirm the field after permission prompts.

### Fixed

- Pressing the mic or shortcut again cancels a pending start, including while waiting for consent
  or microphone access. Retrying a slow launch dismisses the older speech window when it connects.
- If you switch fields while Chrome is starting or while you dictate, vtype stops typing when it
  can tell the field has changed. With the floating mic visible, the words that haven't gone in
  wait above the mic. Click the right field and choose **Insert** to put them there.
- Send waits for the final words and checks the field again. A cancelled, incomplete or failed
  insertion no longer sends a draft. A missing stop reply no longer leaves the mic waiting forever.
- The mic stays in recording mode between phrases. Words that need manual paste stay together and
  are reported once when recording stops. Check the field before pasting. A partly completed retry
  offers **Copy full text** so you can check what is already in the field.
- The first-run page waits for the app to confirm consent and the start-at-sign-in setting.
  An interrupted connection can be retried. Microphone errors give separate advice for access,
  a missing device and a device in use.
- The mic size slider matches the typed percentage. Narrow windows fit the controls. Switching
  between templates keeps unfinished edits. Duplicate, incomplete and over-limit lists show
  an error before replacing saved entries.
- Saving a selection checks its source and rejects truncated text. Windows, macOS and X11 read the
  OS selection directly through accessibility services, leaving the clipboard in place.
- Typing rechecks focus during long runs and around navigation keys. An interruption after a
  partial insert no longer retries the whole text. Temporary pastes preserve multiple formats
  and leave newer copies alone when restoring the clipboard.
- Quick changes in settings are saved in order. A change made from the tray while the page is
  saving is preserved, and a failed write is reported even if the next change succeeds.
- On Windows, if vtype cannot safely save the previous clipboard for a paste, it leaves that
  clipboard alone and keeps the words above the mic when the mic is visible.
- On the settings page, saving one thing no longer empties the others. The mode, the mic's size and
  the templates are saved as soon as they are changed, and that used to undo everything typed or
  ticked that still waited for its own Save button. A replacement table or a template that was typed
  also stays when saving it fails, and so do replacement lines that could not be read.
- The settings page can save again once the templates add up to more than 64 KB (three long Japanese
  ones were enough). Before, every change on the page failed from then on, not only the templates.
- Reloading the settings window or the first-run window says how to open it again, instead of "not
  found", and an unsaved choice for "Line breaks into terminals" is no longer lost when the settings
  are opened a second time.
- On Windows, vtype marks restored clipboard contents to stay out of clipboard history (Win+V)
  and the cloud clipboard. If you copy something else during a paste, vtype leaves your new copy
  in place. If a paste was sent but the old clipboard could not be restored, vtype asks you to
  check the result and avoids inserting the same words twice.
- On macOS, typing no longer stops halfway in a field that grows as text goes in, such as a chat box
  starting its second line. vtype took the taller field for another one. Moving to another field
  still stops it. When the words are left on the clipboard, the message names ⌘+V instead of Ctrl+V.
- On Linux, the first tip and the buttons for words kept for later get enough space for their labels.
- On Linux (X11), the hidden Chrome window could take focus as you started dictating, leaving your
  first words waiting to be inserted. vtype now minimizes just the speech window it opened and
  lets the window manager choose which window gets focus.
- On Linux (X11), "Line breaks into terminals" now also covers terminals that do not say through the
  accessibility service that they are one (kitty, Alacritty, xterm and others). Until now a line
  break still ran the command line there.
- On Linux (Wayland) where `ydotool` types, the words no longer appear in the list of running
  programs, which every user of the computer can read, and a backslash in a template is typed as it
  is (`C:\new` used to come out with a line break).
- The settings window and the first-run window say which language they are in, and their text boxes
  have a name, so a screen reader reads them with the right voice and says what each box is for.

### Security

- On Linux, the page server on 127.0.0.1 now looks at who opened a connection, so another user of
  the same computer cannot open the speech page in Chrome's place. The check was there but looked at
  vtype's own end of the connection.
- Where the system gives no home folder for the user, vtype does not start, and says why. It used to
  keep its settings and its Chrome profile in the folder it was started in, which others may be able
  to write to. A command to the running app that never ends is given up at 8 MB.
- serde_json 1.0.157 and rustix 1.1.6, with their security fixes.
- The Linux app includes the security fixes in zbus 5.19.2 and zvariant 5.15.2.

## [0.1.0] - 2026-09-22

The first Chrome Web Store release. Everything below is new, so nothing is listed as changed or
fixed against a published version.

### Added

- Voice input into any text field on a web page. Every visible text field carries a faint mic
  just outside its right edge; a setting narrows that to the field being used.
- Words appear in the field itself, at the caret, while you speak, and are corrected in place.
  Text before and after the caret is left alone, and pages built with React or a rich editor
  react as they would to typing.
- A panel under the mic with three buttons: clear the field, submit the page, start or stop
  recording. A blue waveform moves while recording.
- Recognition runs in the extension's offscreen document with the browser's built-in Web Speech
  API, so the microphone is allowed once for the extension and no site ever asks. In Chrome that
  API sends the audio to Google's speech recognition service; the microphone permission page says
  so above the button that grants the permission.
- The recording is held by the field it started in: switching fields or tabs does not move it,
  and starting one in a second tab stops the first.
- Japanese IME support: the field is not written to while a composition is in progress.
- The mic can be dragged aside when it lands on a button of the site's own, and where it was put
  is remembered per site (at most 50 origins).
- Per-site off switch on the toolbar icon, with the list editable on the settings page (at most
  100 entries, kept in sync and local storage).
- Settings page: what starts a recording (press or hover), which fields carry a mic (all visible
  or only the one in use), and a button that puts every dragged mic back.
- Password, read-only and disabled fields are excluded structurally, by an allowlist of input
  types rather than a denylist.
- English and Japanese throughout, following the browser's language: the store name and summary
  (through the manifest's `__MSG_*` fields), the settings page, the microphone page and every
  message in the panel. Adding a language is adding one `_locales/<code>/messages.json`; the
  build, the tests and the packaging check refuse a locale whose keys do not match.
- An opt-in diagnostic log, off by default, for the one question that cannot be answered
  otherwise: why did a recording stop where it did. It records timings, how often recognition
  restarted, how many characters each result carried and why a recording ended — never what was
  said — in this browser only, at most 300 entries, shown, copied and emptied from the settings
  page.
- `vtype-core`, the recognition engine as a workspace package that renders nothing, so the same
  engine can be used outside the extension.

### Changed

- Nothing: there is no earlier published version to change.

### Fixed

- Nothing: there is no earlier published version to fix.

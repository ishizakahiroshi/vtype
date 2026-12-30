# vtype

English | [日本語](README.ja.md)

Speak into any text field: on a web page, or in any app on your computer.

vtype comes in two forms. They are separate programs, and each works without the other.

- **[The browser extension](#browser-extension)** for Chrome, on the
  [Chrome Web Store](https://chromewebstore.google.com/detail/vtype/nngfilimeplngdjdmgkddlhbdjpmikgn).
  **It works only inside Chrome, on web pages.** Every text field you can see on a page carries a
  faint little mic just outside its right edge; press it and talk, and the words appear in that
  field at the caret while you are still speaking. A search box, a contact form, a rich-text
  message body: if you can type in it, this works in it.
- **[vtype desktop](#desktop)** for Windows, macOS and Linux, on
  [GitHub Releases](https://github.com/ishizakahiroshi/vtype/releases), npm and Homebrew, and for
  Windows also on the [Microsoft Store](https://apps.microsoft.com/detail/9PJSKZSMRV57).
  **It works in any app on your computer, browsers included.** Press a shortcut in any app (a
  text editor, a chat client, a terminal) and what you say is typed there.

Which one works where:

| Where you want to type | Browser extension | vtype desktop |
|---|---|---|
| A web page in Chrome | ✅ | ✅ |
| A web page in another browser (Firefox and others) | ❌ Chrome only | ✅ |
| An app outside the browser (a text editor, a chat client, a terminal) | ❌ | ✅ |
| How you start | Press the mic beside the field | Press the shortcut, or the mic icon |
| What you need | Chrome 116 or newer | Google Chrome installed (it runs in the background) |
| Status | On the Chrome Web Store | On GitHub Releases, npm, Homebrew and the Microsoft Store (Windows) |

Neither brings a speech recognizer of its own. Chrome has speech recognition built in (the Web
Speech API), and vtype borrows it (the desktop app runs Chrome in the background to do so), so
there is no API key, no account, and no cap on how many minutes you may dictate. Extensions that
meter your minutes and sell you more do exist; not being one of them is the point of vtype.

## Browser extension

### Install

Get it from the [Chrome Web Store](https://chromewebstore.google.com/detail/vtype/nngfilimeplngdjdmgkddlhbdjpmikgn)
and press **Add to Chrome**. A tab then asks for the microphone once; allow it there, and no site
will ask you again. Chrome keeps it up to date.

Chrome 116 or newer. Firefox is not supported yet: it ships with `SpeechRecognition` disabled and
has no offscreen documents, so it needs a recognition engine of its own.

### From source

To try a change of your own, or a fix that has not reached the store yet, build it and load it
unpacked:

```sh
pnpm install
pnpm -F vtype-core build
pnpm -F vtype-extension build
```

Then open `chrome://extensions`, turn on **Developer mode**, press **Load unpacked** and choose
`packages/extension/dist`. Turn the store version off first, so that only one vtype is running.
Step-by-step instructions, and what to check once it is loaded, are in
[`packages/extension/README.md`](packages/extension/README.md).

### What it does

- A faint mic on every visible text field, or only on the field you are using — your choice
- Words land in the field as you speak, at the caret, leaving what is around them intact
- A panel for clearing the field, submitting a form, and starting or stopping recording
- From a text field, press **Ctrl+Alt+Shift+V** to focus the mic. **Enter** or **Space** starts
  or stops recording. **Esc** returns to the field. Moving focus alone never starts recording.
- If the field disappears or refuses a result, the panel keeps the words. To move them to another
  field, place the caret there and choose **Insert**. With text selected, **Replace selected text**
  replaces that selection. Check the result before submitting.
- A waveform while recording, so you can see that you are being heard
- Writing waits while a Japanese IME composition is in progress
- Drag the mic aside where it collides with a button of the site's own; it stays where you put it
- Switch vtype off per site from the toolbar icon, and manage that list on the settings page
- No mic on password fields and on fields the site marks for a one-time code, nor on read-only or
  disabled ones
- An opt-in diagnostic log for when a recording behaves oddly: timings and counts, never words
- English and Japanese, following the browser's language. Another language is one file:
  see [adding a language](packages/extension/README.md#adding-a-language)

## Desktop

vtype desktop (Windows, macOS, Linux) takes the same recognition out of the browser: press a
shortcut in any app (a text editor, a chat client, a terminal) and what you say is typed there.
It does not need the extension. It starts Google Chrome in the background, in a Chrome profile of
its own (never your usual one), and uses Chrome's speech recognition; the text is typed into the
app in front. **Google Chrome must be installed.**

### Install

vtype desktop is out. Pick one way for your system:

- **Windows** (x64): the [Microsoft Store](https://apps.microsoft.com/detail/9PJSKZSMRV57), or
  `npm i -g @ishizakahiroshi/vtype` if you have Node.js, or the zip from
  [GitHub Releases](https://github.com/ishizakahiroshi/vtype/releases) (unzip it and double-click
  `vtype.exe`; it runs from wherever you put it). The Store version can be older than the others.
- **macOS** (Apple silicon and Intel): `brew install ishizakahiroshi/tap/vtype` with Homebrew, or
  `npm i -g @ishizakahiroshi/vtype`, or the `macos-universal` tar.gz from GitHub Releases.
- **Linux** (x64): on Debian and Ubuntu, the `.deb` from GitHub Releases
  (`sudo apt install ./vtype_*_amd64.deb`); elsewhere, `npm i -g @ishizakahiroshi/vtype` or the
  `linux-x64` tar.gz. All of them need glibc 2.39 or newer, which Ubuntu 24.04 and Debian 13 have
  and Ubuntu 22.04 and Debian 12 do not.

What differs between them:

- The binaries are not signed, except in the Store version: Windows SmartScreen and macOS may ask
  you to confirm the first time.
- The `.deb` starts vtype at sign-in for every user (each user can switch that off); with the
  others, the first-run screen asks (see below).
- The Store version gets its updates from the Microsoft Store. The others do not update themselves
  yet: quit vtype first (**Quit vtype** in the tray menu), then run the npm command again, run
  `brew upgrade vtype`, or download the new release.

How the packages are made is in [`packages/native/README.md`](packages/native/README.md).

**Feedback from macOS and Linux users is welcome.** In an isolated Linux X11 session, vtype
completed first-run setup and entered Japanese text recognized by Chrome from a test recording.
On Wayland, the checks covered startup, shutdown and keeping the selected mode after a restart.
We haven't run this version on a Mac. If you try it with your microphone and the apps you use,
please [tell us what worked and what didn't](https://github.com/ishizakahiroshi/vtype/issues).

### What it does

- A shortcut from anywhere: Ctrl+Alt+Space on Windows and Linux, Control+Option+V on macOS
  (change it with `vtype settings`)
- A small mic icon near the bottom right, and a tray / menu bar icon with the same controls
- Three input modes that stay until you change them: normal, English, katakana
- Use the button at the top left of the mic to insert a template. In supported apps, select
  text and right-click the mic to save it. vtype reads the OS selection directly and does not
  use the clipboard to register it. If vtype cannot verify the selection, add it manually under
  **Templates** in Settings. You can save up to 100 templates of 8,000 characters each
- With the floating mic visible, words that vtype finishes recognizing while no text field is
  selected wait above the mic. If vtype detects a switch to another ordinary text field, it does
  not type into the new field. Only words still to be entered wait in the bubble. This also works
  when vtype identifies the original field after recording starts. Choose
  **Copy** or click the right field and choose **Insert**. If insertion stops partway through and
  **Copy full text** appears, check the field and paste only the missing part so words already there
  are not repeated. When you stop, vtype groups the words that need manual pasting into one notice
- Sending while recording and automatic sending after a template require a completed insertion
  into the same identifiable field. If sending stops, check the draft and send it yourself
- Nothing is typed into password fields (on Linux, wherever the desktop's accessibility service
  can tell that it is one). Where the system cannot say what kind of field it is, and in
  password prompts inside a terminal, vtype cannot tell and types
- Experimental, off by default (Windows and macOS): a mic beside the text field you are in

### The first time

1. Start vtype. From the Microsoft Store: open it from the Start menu. From the zip: double-click
   `vtype.exe` (or run `vtype`). From npm, Homebrew or the tar.gz: run `vtype` in a terminal
   (`./vtype` in the unpacked folder for the tar.gz). From the `.deb`: it starts at your next
   sign-in, or run `vtype`. Starting vtype again while it runs leaves it in the background on
   Windows. On macOS and Linux, it opens the settings page.
2. Press the shortcut (or the mic icon). A small Chrome window opens once: read what vtype sends
   where and press **Agree and start** (if Chrome asks for the microphone, allow it). The window then closes itself, and
   from then on Chrome runs off screen.
3. The same window has **Start vtype when you sign in**, ticked to begin with. Leave it ticked and
   vtype starts with the OS from then on; clear it and it does not (the Store and `.deb` packages
   start with the OS already, and clearing the box turns that off). To change it later, use the
   same checkbox at the top of the desktop settings on the settings page.
   From the command line, `vtype install` turns it on and, on GNOME, also adds the shortcut (the
   window and the settings page do not add it). `vtype uninstall` turns it off, takes that
   shortcut out, and quits vtype.

If you move vtype, or install it again in another place, start it once from there. Each time vtype
starts, a sign-in entry that starts another copy of vtype is pointed at the one running; it never
adds an entry that is not there. The Store version always starts its own copy.

`vtype settings` (or **Open settings** in the tray menu) opens vtype's own settings page in that
Chrome: the shortcut, the input mode, the replacement table, and how text is typed.

On Windows, you can keep dictating after closing the settings window with **×**. To quit vtype,
right-click the tray icon and choose **Quit vtype**.

To make the mic larger on Windows, right-click the mic or tray icon and choose **Mic size** →
**150%**, for example. Choose **100% (default)** to restore the original size or **Custom size…**
to enter any value from 50% to 500% in settings.

### Commands

```sh
vtype toggle          # start dictation, or stop it if it is running
vtype start           # start
vtype stop            # stop
vtype mode kana       # normal | en | kana
vtype status          # is the speech page connected, is dictation running
vtype settings        # open the settings page
vtype diag            # diagnostic information (never any words you said)
```

The commands talk to the running app, so any launcher can bind them to a key. For example, in
AutoHotkey v2 on Windows:

```ahk
^!k::Run "vtype mode kana"
```

On GNOME, `vtype install` adds Ctrl+Alt+Space as a custom shortcut (Wayland lets no app grab keys
itself); a shortcut of your own under **Settings > Keyboard > Custom Shortcuts** that runs
`vtype toggle` works the same.

### Per system

- macOS: allow vtype in **System Settings > Privacy & Security > Accessibility**, or it cannot type
  into other apps. The binary is not signed, so after an update you may need to allow it again.
- Linux on Wayland uses the desktop's accessibility service (AT-SPI) to verify the field.
  The typing method setting has no effect here. vtype tries the remote desktop portal first
  and stops if the field changes or cannot be confirmed after the permission prompt.
  If pasting cannot start, vtype can try `ydotool` (ASCII only) and, when safe to copy,
  offer manual paste. A line break can run a command in a terminal. With **Line breaks into
  terminals** at its default, vtype skips `ydotool` for multiline text in possible terminals. There is
  no floating mic icon on Wayland; use the top bar icon.

## Reporting a problem

**Report a problem**, on the extension's settings page and in the desktop app's tray menu, opens a
new GitHub issue in your browser with the OS and version filled in. Nothing is sent until you
submit it yourself. In the desktop app, **Copy diagnostic info** in the tray menu puts the OS,
version, settings and recent errors on the clipboard for you to paste; it never includes audio or
what you said.

## Privacy

vtype hands your voice to the browser's own speech recognition. **In Chrome, that recognition
works by the browser sending the audio to Google's speech recognition service**, so what you say
reaches Google. That is the thing to know before you speak, and the microphone permission page
says it above the button that grants the permission.

Nothing else leaves your browser. vtype sends nothing to its developer, and has no server to send
it to. It collects no personal information, no browsing history, no page content and no
analytics, and it keeps no transcript history. The desktop app sends nothing over the network
either: it asks for your consent before the first recording, then uses Chrome's recognition in
the same way (so what you say reaches Google through Chrome), and it talks only to that Chrome on
your own computer. The full text is in [PRIVACY.md](PRIVACY.md).

**About vtype**, at the end of the extension's settings page and in the desktop app's tray menu,
says this again, with the version, the developer, the source and the licenses.

## Repository layout

| Path | What it is |
|---|---|
| `packages/core` | `vtype-core`: the recognition engine. Renders nothing; the caller owns every pixel |
| `packages/extension` | The Chrome MV3 extension. Builds to `dist/`, which is what you load |
| `packages/extension/_locales` | Every user-facing string, one file per language ([adding one](packages/extension/README.md#adding-a-language)) |
| `packages/native` | vtype desktop: one Rust program for Windows, macOS and Linux, and its packaging ([details](packages/native/README.md)) |
| `scripts/` | Validation, store packaging and the secrets-scan gate |
| `docs/store/` | The Chrome Web Store listing text, privacy policy and per-version submission notes |
| `spike/mic-permission` | A throwaway spike that established how the microphone permission works. Not shipped |

Development commands, from the repository root:

```sh
pnpm -r build        # core first, then the extension (the extension needs core's dist/)
pnpm -r typecheck
pnpm -r test
```

## License

[MIT](LICENSE).

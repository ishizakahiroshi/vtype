//! Clipboard ownership, snapshots and writes for the short time voice text has to replace it.

use std::thread;
use std::time::Duration;

use windows_sys::Win32::Foundation::{GetLastError, GlobalFree, SetLastError, ERROR_SUCCESS, HANDLE, HWND};
use windows_sys::Win32::Graphics::Gdi::{DeleteEnhMetaFile, DeleteMetaFile, DeleteObject};
use windows_sys::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, EnumClipboardFormats, GetClipboardData, GetClipboardOwner,
    GetClipboardSequenceNumber, OpenClipboard, RegisterClipboardFormatW, SetClipboardData, METAFILEPICT,
};
use windows_sys::Win32::System::Memory::{
    GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock, GMEM_MOVEABLE, GMEM_ZEROINIT,
};
use windows_sys::Win32::System::Ole::{
    OleDuplicateData, CF_BITMAP, CF_DSPBITMAP, CF_DSPENHMETAFILE, CF_DSPMETAFILEPICT, CF_ENHMETAFILE, CF_GDIOBJFIRST,
    CF_GDIOBJLAST, CF_METAFILEPICT, CF_OWNERDISPLAY, CF_PALETTE, CF_PRIVATEFIRST, CF_PRIVATELAST,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DestroyWindow, GetForegroundWindow, GetGUIThreadInfo, GetWindowThreadProcessId, GUITHREADINFO,
    HWND_MESSAGE,
};

use super::uia::InputSource;
use crate::platform::PlatformError;

const CF_UNICODETEXT: u32 = 13;
const OPEN_ATTEMPTS: usize = 20;
const OPEN_RETRY_DELAY: Duration = Duration::from_millis(10);
const EXCLUSION_FORMATS: [&str; 3] =
    ["ExcludeClipboardContentFromMonitorProcessing", "CanUploadToCloudClipboard", "CanIncludeInClipboardHistory"];

struct Entry {
    format: u32,
    handle: HANDLE,
}

impl Drop for Entry {
    fn drop(&mut self) {
        unsafe {
            match self.format as u16 {
                CF_BITMAP | CF_PALETTE => {
                    DeleteObject(self.handle);
                }
                CF_ENHMETAFILE => {
                    DeleteEnhMetaFile(self.handle);
                }
                CF_METAFILEPICT => {
                    // The OLE copy owns both a movable block and the metafile inside it.
                    if GlobalSize(self.handle) >= std::mem::size_of::<METAFILEPICT>() {
                        let picture = GlobalLock(self.handle).cast::<METAFILEPICT>();
                        if !picture.is_null() {
                            DeleteMetaFile((*picture).hMF);
                            GlobalUnlock(self.handle);
                        }
                    }
                    GlobalFree(self.handle);
                }
                _ => {
                    GlobalFree(self.handle);
                }
            }
        }
    }
}

struct ClipboardSnapshot {
    entries: Vec<Entry>,
    markers: Vec<Entry>,
}

struct ClipboardOwner(HWND);

impl ClipboardOwner {
    fn new() -> Result<Self, PlatformError> {
        let hwnd = unsafe {
            CreateWindowExW(
                0,
                windows_sys::w!("STATIC"),
                windows_sys::w!(""),
                0,
                0,
                0,
                0,
                0,
                HWND_MESSAGE,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null(),
            )
        };
        if hwnd.is_null() {
            Err(PlatformError::ClipboardUnavailable)
        } else {
            Ok(Self(hwnd))
        }
    }
}

impl Drop for ClipboardOwner {
    fn drop(&mut self) {
        unsafe { DestroyWindow(self.0) };
    }
}

/// Holds the clipboard open with a real, message-only owner. CloseClipboard runs before the HWND
/// is destroyed, including on every early return.
struct ClipboardAccess {
    owner: ClipboardOwner,
    opened: bool,
}

impl ClipboardAccess {
    fn open() -> Result<Self, PlatformError> {
        let mut access = Self { owner: ClipboardOwner::new()?, opened: false };
        access.reopen()?;
        Ok(access)
    }

    fn reopen(&mut self) -> Result<(), PlatformError> {
        if self.opened {
            return Ok(());
        }
        for _ in 0..OPEN_ATTEMPTS {
            if unsafe { OpenClipboard(self.owner.0) } != 0 {
                self.opened = true;
                return Ok(());
            }
            thread::sleep(OPEN_RETRY_DELAY);
        }
        Err(PlatformError::ClipboardUnavailable)
    }

    fn close(&mut self) {
        if self.opened {
            unsafe { CloseClipboard() };
            self.opened = false;
        }
    }

    fn sequence(&self) -> u32 {
        unsafe { GetClipboardSequenceNumber() }
    }

    fn empty(&self) -> bool {
        unsafe { EmptyClipboard() != 0 }
    }

    fn set_raw(&self, format: u32, handle: HANDLE) -> bool {
        !unsafe { SetClipboardData(format, handle) }.is_null()
    }

    fn is_current(&self, sequence: u32) -> bool {
        sequence_is_current(sequence, self.sequence()) && (unsafe { GetClipboardOwner() }) == self.owner.0
    }
}

impl Drop for ClipboardAccess {
    fn drop(&mut self) {
        self.close();
    }
}

fn sequence_is_current(expected: u32, current: u32) -> bool {
    expected != 0 && expected == current
}

/// Puts dictated text on the clipboard and keeps the previous formats until the paste is done.
/// Restoration is conditional so a user's later copy is never replaced by the old snapshot.
pub(super) struct TemporaryClipboardText {
    snapshot: ClipboardSnapshot,
    access: ClipboardAccess,
    sequence: u32,
}

impl TemporaryClipboardText {
    pub(super) fn install(text: &str) -> Result<Self, PlatformError> {
        let mut access = ClipboardAccess::open()?;
        let snapshot = collect_open(&access)?;
        let payload = unrecorded_text(text)?;
        if access.sequence() == 0 || !access.empty() {
            return Err(PlatformError::ClipboardUnavailable);
        }
        if !put_back(payload, |format, handle| access.set_raw(format, handle), || {}).is_empty() {
            // EmptyClipboard succeeded; put the old formats back before releasing the owner.
            restore_open(&access, snapshot)?;
            return Err(PlatformError::ClipboardUnavailable);
        }
        access.close();
        let sequence = access.sequence();
        if sequence == 0 {
            return Err(PlatformError::ClipboardRestoreFailed { paste_sent: false });
        }
        if !access.is_current(sequence) {
            return Err(PlatformError::ClipboardUnavailable);
        }
        Ok(Self { snapshot, access, sequence })
    }

    pub(super) fn is_current(&self) -> bool {
        self.access.is_current(self.sequence)
    }

    /// Returns false when another clipboard change won the race; that new content is left alone.
    pub(super) fn restore_if_unchanged(mut self) -> Result<bool, PlatformError> {
        if !self.access.is_current(self.sequence) {
            return Ok(false);
        }
        self.access.reopen().map_err(|_| PlatformError::ClipboardRestoreFailed { paste_sent: false })?;
        if !self.access.is_current(self.sequence) {
            return Ok(false);
        }
        restore_open(&self.access, self.snapshot)?;
        Ok(true)
    }
}

pub(super) fn set_unrecorded_text(text: &str) -> Result<(), PlatformError> {
    // This is an intentional copy action. Capture first so a failed write can leave the old
    // clipboard untouched; once the write succeeds, dropping the snapshot discards its copies.
    let _temporary = TemporaryClipboardText::install(text)?;
    Ok(())
}

fn restore_open(access: &ClipboardAccess, mut snapshot: ClipboardSnapshot) -> Result<(), PlatformError> {
    // Even a partial restore needs the exclusions before CloseClipboard notifies history.
    restore_after_empty(
        &mut snapshot.entries,
        || access.empty(),
        |format, handle| access.set_raw(format, handle),
        || put_back(snapshot.markers, |format, handle| access.set_raw(format, handle), || {}),
    )
    .map_err(|failed| {
        if !failed.is_empty() {
            tracing::warn!(count = failed.len(), "some clipboard formats could not be restored");
        }
        PlatformError::ClipboardRestoreFailed { paste_sent: false }
    })
}

fn restore_after_empty(
    entries: &mut Vec<Entry>,
    empty: impl FnOnce() -> bool,
    set: impl FnMut(u32, HANDLE) -> bool,
    mark: impl FnOnce() -> Vec<u32>,
) -> Result<(), Vec<u32>> {
    if !empty() {
        return Err(Vec::new());
    }
    let mut unmarked = Vec::new();
    let mut failed = put_back(std::mem::take(entries), set, || unmarked = mark());
    failed.extend(unmarked);
    if failed.is_empty() {
        Ok(())
    } else {
        Err(failed)
    }
}

/// Puts owned handles on the open clipboard. Failed handles remain ours and are freed here.
fn put_back(entries: Vec<Entry>, mut set: impl FnMut(u32, HANDLE) -> bool, mark: impl FnOnce()) -> Vec<u32> {
    let mut failed = Vec::new();
    let empty = entries.is_empty();
    for entry in entries {
        if !set(entry.format, entry.handle) {
            failed.push(entry.format);
        } else {
            // SetClipboardData owns this handle now.
            std::mem::forget(entry);
        }
    }
    if !empty {
        mark();
    }
    failed
}

/// Copies every format that `next` lists (0 starts and ends the list).
fn collect(
    mut next: impl FnMut(u32) -> u32,
    data: impl Fn(u32) -> HANDLE,
    duplicate: impl Fn(u32, HANDLE) -> HANDLE,
) -> Result<ClipboardSnapshot, PlatformError> {
    let mut snapshot = ClipboardSnapshot { entries: Vec::new(), markers: Vec::new() };
    let mut format = 0;
    loop {
        let listed = next(format);
        if listed == 0 {
            return Ok(snapshot);
        }
        format = listed;
        // Owner-managed or custom display data can require WM_DESTROYCLIPBOARD
        // or the source program's rendering window. Leave that clipboard untouched.
        if matches!(format as u16, CF_PRIVATEFIRST..=CF_PRIVATELAST | CF_GDIOBJFIRST..=CF_GDIOBJLAST
            | CF_OWNERDISPLAY | CF_DSPBITMAP | CF_DSPMETAFILEPICT | CF_DSPENHMETAFILE)
        {
            return Err(PlatformError::ClipboardUnavailable);
        }
        let source = data(format);
        if source.is_null() {
            // Even one unavailable (e.g. delayed) format would be lost by EmptyClipboard.
            return Err(PlatformError::ClipboardUnavailable);
        }
        let handle = duplicate(format, source);
        if handle.is_null() {
            return Err(PlatformError::ClipboardUnavailable);
        }
        snapshot.entries.push(Entry { format, handle });
    }
}

fn collect_open(access: &ClipboardAccess) -> Result<ClipboardSnapshot, PlatformError> {
    debug_assert!(access.opened);
    let mut enum_failed = false;
    let snapshot = collect(
        |format| {
            unsafe { SetLastError(ERROR_SUCCESS) };
            let next = unsafe { EnumClipboardFormats(format) };
            if next == 0 && (unsafe { GetLastError() }) != ERROR_SUCCESS {
                enum_failed = true;
            }
            next
        },
        |format| unsafe { GetClipboardData(format) },
        |format, source| unsafe { OleDuplicateData(source, format as u16, 0) },
    );
    if enum_failed {
        return Err(PlatformError::ClipboardUnavailable);
    }
    let mut snapshot = snapshot?;
    // Prepare the history and cloud exclusions before risking the original clipboard.
    if !snapshot.entries.is_empty() {
        snapshot.markers = exclusion_markers()?;
    }
    Ok(snapshot)
}

fn register_format(name: &str) -> Result<u32, PlatformError> {
    let wide: Vec<u16> = name.encode_utf16().chain(std::iter::once(0)).collect();
    let format = unsafe { RegisterClipboardFormatW(wide.as_ptr()) };
    if format == 0 {
        Err(PlatformError::ClipboardUnavailable)
    } else {
        Ok(format)
    }
}

fn movable_dword(format: u32) -> Result<Entry, PlatformError> {
    let handle = unsafe { GlobalAlloc(GMEM_MOVEABLE | GMEM_ZEROINIT, std::mem::size_of::<u32>()) };
    if handle.is_null() {
        return Err(PlatformError::ClipboardUnavailable);
    }
    Ok(Entry { format, handle })
}

fn exclusion_markers() -> Result<Vec<Entry>, PlatformError> {
    EXCLUSION_FORMATS.into_iter().map(|name| movable_dword(register_format(name)?)).collect()
}

fn unrecorded_text(text: &str) -> Result<Vec<Entry>, PlatformError> {
    let units: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
    let size = units.len().checked_mul(std::mem::size_of::<u16>()).ok_or(PlatformError::ClipboardUnavailable)?;
    let handle = unsafe { GlobalAlloc(GMEM_MOVEABLE | GMEM_ZEROINIT, size) };
    if handle.is_null() {
        return Err(PlatformError::ClipboardUnavailable);
    }
    let data = unsafe { GlobalLock(handle) };
    if data.is_null() {
        unsafe { GlobalFree(handle) };
        return Err(PlatformError::ClipboardUnavailable);
    }
    unsafe { std::ptr::copy_nonoverlapping(units.as_ptr(), data.cast::<u16>(), units.len()) };
    unsafe { GlobalUnlock(handle) };
    let mut entries = vec![Entry { format: CF_UNICODETEXT, handle }];
    entries.extend(exclusion_markers()?);
    Ok(entries)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct CopyState {
    sequence: u32,
    owner: HWND,
    window: HWND,
    pid: u32,
}

impl CopyState {
    fn current() -> Self {
        unsafe {
            let sequence = GetClipboardSequenceNumber();
            let owner = GetClipboardOwner();
            let mut pid = 0;
            let window = GetForegroundWindow();
            // A sibling control can share both process and top-level window with the selection.
            let mut gui = GUITHREADINFO { cbSize: std::mem::size_of::<GUITHREADINFO>() as u32, ..Default::default() };
            if !owner.is_null() && (owner == window || (GetGUIThreadInfo(0, &mut gui) != 0 && owner == gui.hwndFocus)) {
                GetWindowThreadProcessId(owner, &mut pid);
            }
            Self { sequence, owner, window, pid }
        }
    }

    fn text(self) -> Option<String> {
        // Hold the clipboard open across validation and reading. A separate arboard open
        // could pick up a different copy between the owner check and GetClipboardData.
        let _access = ClipboardAccess::open().ok()?;
        if Self::current() != self {
            return None;
        }
        unsafe {
            let handle = GetClipboardData(CF_UNICODETEXT);
            // Delayed rendering can change the sequence during GetClipboardData.
            if handle.is_null() || Self::current() != self {
                return None;
            }
            let size = GlobalSize(handle);
            if size == 0 || size > isize::MAX as usize {
                return None;
            }
            let data = GlobalLock(handle).cast::<u16>();
            if data.is_null() {
                return None;
            }
            // The handle belongs to Windows. Never scan beyond its allocation or free it.
            let units = std::slice::from_raw_parts(data, size / std::mem::size_of::<u16>());
            let text = units.iter().position(|&u| u == 0).and_then(|n| String::from_utf16(&units[..n]).ok());
            GlobalUnlock(handle);
            text
        }
    }
}

impl ClipboardSnapshot {
    fn restore_if_unchanged(self, expected: CopyState) -> Result<bool, PlatformError> {
        if CopyState::current() != expected {
            return Ok(false);
        }
        let access =
            ClipboardAccess::open().map_err(|_| PlatformError::ClipboardRestoreFailed { paste_sent: false })?;
        if CopyState::current() != expected {
            return Ok(false);
        }
        restore_open(&access, self)?;
        Ok(true)
    }
}

pub(super) fn copy_selection_with_snapshot(
    source: &InputSource,
    press_copy: impl FnOnce() -> Result<(), PlatformError>,
) -> Result<Option<String>, PlatformError> {
    let (snapshot, before) = {
        let access = ClipboardAccess::open()?;
        (collect_open(&access)?, access.sequence())
    };
    copy_with(
        before,
        (source.window, source.pid),
        || source.is_current(),
        press_copy,
        CopyState::current,
        CopyState::text,
        |state| snapshot.restore_if_unchanged(state),
    )
}

fn copy_with(
    before: u32,
    source: (HWND, u32),
    focused: impl Fn() -> bool,
    press_copy: impl FnOnce() -> Result<(), PlatformError>,
    current: impl Fn() -> CopyState,
    read: impl FnOnce(CopyState) -> Option<String>,
    restore: impl FnOnce(CopyState) -> Result<bool, PlatformError>,
) -> Result<Option<String>, PlatformError> {
    if !focused() || !sequence_is_current(before, current().sequence) {
        return Err(PlatformError::ClipboardUnavailable);
    }
    press_copy()?;
    for _ in 0..10 {
        thread::sleep(Duration::from_millis(30));
        if !focused() {
            return Ok(None);
        }
        let state = current();
        if state.sequence == before {
            continue;
        }
        if state.sequence == 0 || state.owner.is_null() || (state.window, state.pid) != source {
            return Ok(None);
        }
        let Some(text) = read(state).filter(|text| !text.is_empty()) else { return Ok(None) };
        if !focused() || current() != state || !restore(state)? {
            return Ok(None);
        }
        return Ok(Some(text));
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use windows_sys::Win32::System::Memory::{GlobalAlloc, GMEM_MOVEABLE};
    use windows_sys::Win32::UI::WindowsAndMessaging::{IsWindow, IsWindowVisible};

    use super::*;

    // Exercise real Win32 allocation and OLE duplication with synthetic payloads only.
    // No OpenClipboard, EmptyClipboard, disk access or user's clipboard is involved.
    #[test]
    fn unicode_dib_and_file_list_survive_an_ole_snapshot_round_trip() {
        use windows_sys::Win32::System::Ole::{CF_DIB, CF_HDROP};

        let wide = |s: &str| s.encode_utf16().flat_map(u16::to_le_bytes).collect::<Vec<_>>();
        // A 1x1 32-bit BITMAPINFOHEADER and its single pixel.
        let mut dib = vec![0u8; 44];
        dib[..4].copy_from_slice(&40u32.to_le_bytes());
        dib[4..8].copy_from_slice(&1i32.to_le_bytes());
        dib[8..12].copy_from_slice(&1i32.to_le_bytes());
        dib[12..14].copy_from_slice(&1u16.to_le_bytes());
        dib[14..16].copy_from_slice(&32u16.to_le_bytes());
        dib[20..24].copy_from_slice(&4u32.to_le_bytes());
        dib[40..].copy_from_slice(&[9, 53, 128, 255]);
        // DROPFILES followed by a double-NUL-terminated UTF-16 list.
        let mut files = vec![0u8; 20];
        files[..4].copy_from_slice(&20u32.to_le_bytes());
        files[16..20].copy_from_slice(&1u32.to_le_bytes());
        files.extend(wide("C:\\test\\one.txt\0C:\\test\\二.txt\0\0"));
        let formats = [(CF_UNICODETEXT, wide("テスト🎤\0")), (CF_DIB as u32, dib), (CF_HDROP as u32, files)];
        let original: Vec<_> = formats
            .iter()
            .map(|(format, bytes)| unsafe {
                let handle = GlobalAlloc(GMEM_MOVEABLE, bytes.len());
                assert!(!handle.is_null());
                let dst = GlobalLock(handle).cast::<u8>();
                assert!(!dst.is_null());
                std::ptr::copy_nonoverlapping(bytes.as_ptr(), dst, bytes.len());
                GlobalUnlock(handle);
                Entry { format: *format, handle }
            })
            .collect();
        let snapshot = collect(
            |previous| {
                let i = original.iter().position(|e| e.format == previous).map_or(0, |i| i + 1);
                original.get(i).map_or(0, |e| e.format)
            },
            |format| original.iter().find(|e| e.format == format).unwrap().handle,
            |format, handle| unsafe { OleDuplicateData(handle, format as u16, 0) },
        )
        .unwrap();
        assert_eq!(snapshot.entries.len(), original.len());
        for (copy, source) in snapshot.entries.iter().zip(&original) {
            assert_ne!(copy.handle, source.handle);
        }
        drop(original);
        let mut restored = Vec::new();
        let failed = put_back(
            snapshot.entries,
            |format, handle| {
                restored.push(Entry { format, handle });
                true
            },
            || {},
        );
        assert!(failed.is_empty());
        assert_eq!(restored.len(), formats.len());
        for (entry, (format, bytes)) in restored.iter().zip(formats) {
            assert_eq!(entry.format, format);
            unsafe {
                assert!(GlobalSize(entry.handle) >= bytes.len());
                let src = GlobalLock(entry.handle).cast::<u8>();
                assert!(!src.is_null());
                let actual = std::slice::from_raw_parts(src, bytes.len()).to_vec();
                GlobalUnlock(entry.handle);
                assert_eq!(actual, bytes);
            }
        }
    }

    fn collected(
        missing: Option<u32>,
        duplicate: impl Fn(u32, HANDLE) -> HANDLE,
    ) -> Result<ClipboardSnapshot, PlatformError> {
        let next = |format| match format {
            0 => 13,
            13 => 49200,
            49200 => 49300,
            _ => 0,
        };
        let data = |format| if Some(format) == missing { std::ptr::null_mut() } else { std::ptr::dangling_mut() };
        collect(next, data, duplicate)
    }

    #[test]
    fn only_a_truly_empty_clipboard_can_be_restored_as_empty() {
        for first in [0, CF_UNICODETEXT, CF_PRIVATEFIRST as u32, CF_GDIOBJFIRST as u32, CF_OWNERDISPLAY as u32] {
            let result = collect(
                |previous| if previous == 0 { first } else { 0 },
                |format| {
                    assert_eq!(format, CF_UNICODETEXT);
                    std::ptr::null_mut()
                },
                |_, _| panic!("nothing to duplicate"),
            );
            assert_eq!(result.is_ok(), first == 0);
        }
    }

    #[test]
    fn an_unreadable_format_anywhere_prevents_overwriting_the_clipboard() {
        for missing in [13, 49200, 49300] {
            let result = collected(Some(missing), |_, _| unsafe { GlobalAlloc(GMEM_MOVEABLE, 4) });
            assert!(matches!(result, Err(PlatformError::ClipboardUnavailable)));
        }
    }

    #[test]
    fn data_that_cannot_be_copied_is_reported_as_clipboard_unavailable() {
        for failed in [13, 49200, 49300] {
            let result = collected(None, |format, _| {
                if format == failed {
                    std::ptr::null_mut()
                } else {
                    unsafe { GlobalAlloc(GMEM_MOVEABLE, 4) }
                }
            });
            assert!(matches!(result, Err(PlatformError::ClipboardUnavailable)));
        }
    }

    #[test]
    fn message_only_owner_is_hidden_and_destroyed_after_use() {
        let owner = ClipboardOwner::new().unwrap();
        let hwnd = owner.0;
        assert_eq!(unsafe { IsWindowVisible(hwnd) }, 0);
        assert_ne!(unsafe { IsWindow(hwnd) }, 0);
        drop(owner);
        assert_eq!(unsafe { IsWindow(hwnd) }, 0);
    }

    #[test]
    fn empty_failure_does_not_give_up_snapshot_entries() {
        let snapshot = collected(None, |_, _| unsafe { GlobalAlloc(GMEM_MOVEABLE, 4) }).unwrap();
        let mut entries = snapshot.entries;
        let calls = std::cell::Cell::new(0);
        let result = restore_after_empty(
            &mut entries,
            || false,
            |_, _| {
                calls.set(calls.get() + 1);
                true
            },
            || panic!("the original clipboard is still intact"),
        );
        assert_eq!(result, Err(vec![]));
        assert_eq!(calls.get(), 0);
        assert_eq!(entries.iter().map(|e| e.format).collect::<Vec<_>>(), [13, 49200, 49300]);
        drop(entries);
    }

    #[test]
    fn partial_restore_reports_the_missing_format_and_keeps_restoring() {
        let mut entries = collected(None, |_, _| unsafe { GlobalAlloc(GMEM_MOVEABLE, 4) }).unwrap().entries;
        let mut restored = Vec::new();
        let marked = std::cell::Cell::new(false);
        let result = restore_after_empty(
            &mut entries,
            || true,
            |format, handle| {
                if format == 49200 {
                    return false;
                }
                restored.push(Entry { format, handle });
                true
            },
            || {
                marked.set(true);
                vec![49400] // One exclusion marker also failed.
            },
        );
        assert_eq!(result, Err(vec![49200, 49400]));
        assert!(entries.is_empty());
        assert_eq!(restored.iter().map(|e| e.format).collect::<Vec<_>>(), [13, 49300]);
        assert!(marked.get());
    }

    #[test]
    fn new_user_clipboard_sequence_skips_snapshot_restoration() {
        assert!(sequence_is_current(7, 7));
        assert!(!sequence_is_current(7, 8));
        assert!(!sequence_is_current(0, 0));
    }

    fn copy_state(sequence: u32) -> CopyState {
        let window = std::ptr::dangling_mut();
        CopyState { sequence, owner: window, window, pid: 7 }
    }

    #[test]
    fn a_copy_from_another_process_window_or_unknown_owner_is_never_read_or_restored() {
        let fresh = copy_state(11);
        for change in [
            CopyState { pid: 8, ..fresh },
            CopyState { pid: 0, ..fresh },
            CopyState { window: std::ptr::null_mut(), ..fresh },
            CopyState { owner: std::ptr::null_mut(), ..fresh },
            copy_state(0),
            copy_state(10),
        ] {
            let state = std::cell::Cell::new(copy_state(10));
            let result = copy_with(
                10,
                (fresh.window, fresh.pid),
                || true,
                || {
                    state.set(change);
                    Ok(())
                },
                || state.get(),
                |_| panic!("unrelated clipboard"),
                |_| panic!("must not restore over it"),
            );
            assert_eq!(result, Ok(None));
        }
    }

    #[test]
    fn only_a_fresh_copy_from_the_same_field_can_become_a_template() {
        let fresh = copy_state(11);
        let source = (fresh.window, fresh.pid);
        for (before, focused) in [(0, true), (9, true), (10, false)] {
            let result = copy_with(
                before,
                source,
                || focused,
                || panic!("snapshot is stale or focus moved"),
                || copy_state(10),
                |_| unreachable!(),
                |_| unreachable!(),
            );
            assert_eq!(result, Err(PlatformError::ClipboardUnavailable));
        }

        let copy = |after, same_field, text: Option<&str>, restored: Option<_>| {
            let state = std::cell::Cell::new(copy_state(10));
            let focused = std::cell::Cell::new(true);
            copy_with(
                10,
                source,
                || focused.get(),
                || {
                    state.set(fresh);
                    Ok(())
                },
                || state.get(),
                |seen| {
                    assert_eq!(seen, fresh);
                    focused.set(same_field);
                    state.set(after);
                    text.map(str::to_owned)
                },
                |seen| {
                    assert_eq!(seen, fresh);
                    restored.expect("ambiguous copy must be left alone")
                },
            )
        };
        let text = Some("選択🎤");
        let different_owner = CopyState { owner: std::ptr::null_mut(), ..fresh };
        assert_eq!(copy(fresh, false, text, None), Ok(None));
        assert_eq!(copy(different_owner, true, text, None), Ok(None));
        assert_eq!(copy(copy_state(12), true, text, None), Ok(None));
        assert_eq!(copy(fresh, true, None, None), Ok(None));
        assert_eq!(copy(fresh, true, text, Some(Ok(false))), Ok(None));
        let failure = PlatformError::ClipboardRestoreFailed { paste_sent: false };
        assert_eq!(copy(fresh, true, text, Some(Err(failure.clone()))), Err(failure));
        assert_eq!(copy(fresh, true, text, Some(Ok(true))), Ok(text.map(str::to_owned)));
    }

    #[test]
    fn restored_formats_are_marked_not_to_be_recorded_again() {
        let entries = vec![
            Entry { format: 13, handle: unsafe { GlobalAlloc(GMEM_MOVEABLE, 4) } },
            Entry { format: 49300, handle: unsafe { GlobalAlloc(GMEM_MOVEABLE, 4) } },
        ];
        let marked = std::cell::Cell::new(false);
        let failed = put_back(
            entries,
            |format, handle| {
                if format == 49300 {
                    false
                } else {
                    unsafe { GlobalFree(handle) };
                    true
                }
            },
            || marked.set(true),
        );
        assert_eq!(failed, [49300]);
        assert!(marked.get());
    }

    #[test]
    fn unrecorded_text_is_unicode_nul_terminated_and_has_all_exclusion_formats() {
        let entries = unrecorded_text("日本語 🎤").unwrap();
        assert_eq!(entries.len(), 1 + EXCLUSION_FORMATS.len());
        assert_eq!(entries[0].format, CF_UNICODETEXT);
        let data = unsafe { GlobalLock(entries[0].handle) }.cast::<u16>();
        assert!(!data.is_null());
        let actual = unsafe { std::slice::from_raw_parts(data, "日本語 🎤".encode_utf16().count() + 1) };
        let expected: Vec<u16> = "日本語 🎤".encode_utf16().chain(std::iter::once(0)).collect();
        assert_eq!(actual, expected);
        unsafe { GlobalUnlock(entries[0].handle) };
        let markers: Vec<_> = EXCLUSION_FORMATS.iter().map(|name| register_format(name).unwrap()).collect();
        assert_eq!(entries[1..].iter().map(|entry| entry.format).collect::<Vec<_>>(), markers);
        for marker in &entries[1..] {
            let value = unsafe { GlobalLock(marker.handle) }.cast::<u32>();
            assert!(!value.is_null());
            let flags = unsafe { value.read() };
            unsafe { GlobalUnlock(marker.handle) };
            assert_eq!(flags, 0);
        }
        drop(entries);
    }
}

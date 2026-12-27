//! Whole-clipboard snapshots for the short time voice text has to replace it.

use std::thread;
use std::time::Duration;

use windows_sys::Win32::Foundation::{GlobalFree, HANDLE};
use windows_sys::Win32::Graphics::Gdi::{DeleteEnhMetaFile, DeleteObject};
use windows_sys::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, EnumClipboardFormats, GetClipboardData, GetClipboardSequenceNumber, OpenClipboard,
    SetClipboardData,
};
use windows_sys::Win32::System::Ole::OleDuplicateData;

use super::inject::mark_unrecorded;
use crate::platform::PlatformError;

const CF_BITMAP: u32 = 2;
const CF_PALETTE: u32 = 9;
const CF_ENHMETAFILE: u32 = 14;
const OPEN_ATTEMPTS: usize = 20;
const OPEN_RETRY_DELAY: Duration = Duration::from_millis(10);

struct Entry {
    format: u32,
    handle: HANDLE,
}

pub struct ClipboardSnapshot {
    entries: Vec<Entry>,
}

fn open_clipboard() -> bool {
    for _ in 0..OPEN_ATTEMPTS {
        if unsafe { OpenClipboard(std::ptr::null_mut()) } != 0 {
            return true;
        }
        thread::sleep(OPEN_RETRY_DELAY);
    }
    false
}

fn free_entry(entry: &Entry) {
    unsafe {
        match entry.format {
            CF_BITMAP | CF_PALETTE => {
                DeleteObject(entry.handle);
            }
            CF_ENHMETAFILE => {
                DeleteEnhMetaFile(entry.handle);
            }
            _ => {
                GlobalFree(entry.handle);
            }
        }
    }
}

impl Drop for ClipboardSnapshot {
    fn drop(&mut self) {
        for entry in &self.entries {
            free_entry(entry);
        }
    }
}

pub fn copy_selection_with_snapshot(
    press_copy: impl FnOnce() -> Result<(), PlatformError>,
) -> Result<Option<String>, PlatformError> {
    let snapshot = ClipboardSnapshot::capture()?;
    let mut clipboard = arboard::Clipboard::new().map_err(PlatformError::failed)?;
    let sequence_before = unsafe { GetClipboardSequenceNumber() };
    let pressed = press_copy();
    let mut copied = None;
    let mut clipboard_changed = false;
    if pressed.is_ok() {
        for _ in 0..10 {
            thread::sleep(Duration::from_millis(30));
            if unsafe { GetClipboardSequenceNumber() } == sequence_before {
                continue;
            }
            clipboard_changed = true;
            if let Ok(text) = clipboard.get_text() {
                if !text.is_empty() {
                    copied = Some(text);
                }
            }
            break;
        }
    }
    if clipboard_changed {
        // The selection was read either way.
        if let Err(e) = snapshot.restore() {
            tracing::warn!(error = %e, "could not put the old clipboard content back");
        }
    }
    pressed.map(|()| copied)
}

/// Puts the entries on the clipboard and says which ones it did not take. What goes back is what
/// the user copied earlier, so it is marked (`mark`) not to be recorded as copied again.
fn put_back(entries: Vec<Entry>, set: impl Fn(u32, HANDLE) -> bool, mark: impl FnOnce()) -> Vec<u32> {
    let mut failed = Vec::new();
    let empty = entries.is_empty();
    for entry in entries {
        if !set(entry.format, entry.handle) {
            failed.push(entry.format);
            free_entry(&entry);
        }
    }
    if !empty {
        mark();
    }
    failed
}

/// Copies every format that `next` lists (0 starts and ends the list).
fn collect(
    next: impl Fn(u32) -> u32,
    data: impl Fn(u32) -> HANDLE,
    duplicate: impl Fn(u32, HANDLE) -> HANDLE,
) -> Result<ClipboardSnapshot, PlatformError> {
    let mut snapshot = ClipboardSnapshot { entries: Vec::new() };
    let mut format = 0;
    loop {
        format = next(format);
        if format == 0 {
            return Ok(snapshot);
        }
        let source = data(format);
        if source.is_null() {
            // Listed, but the program that put it there does not hand it over: nothing to keep.
            tracing::debug!(format, "a clipboard format without data was left out");
            continue;
        }
        let handle = duplicate(format, source);
        if handle.is_null() {
            return Err(PlatformError::Failed(format!("clipboard format {format} could not be copied")));
        }
        snapshot.entries.push(Entry { format, handle });
    }
}

impl ClipboardSnapshot {
    pub fn capture() -> Result<ClipboardSnapshot, PlatformError> {
        if !open_clipboard() {
            return Err(PlatformError::Failed("the clipboard is busy".into()));
        }
        let snapshot = collect(
            |format| unsafe { EnumClipboardFormats(format) },
            |format| unsafe { GetClipboardData(format) },
            |format, source| unsafe { OleDuplicateData(source, format as u16, 0) },
        );
        unsafe { CloseClipboard() };
        snapshot
    }

    pub fn restore(mut self) -> Result<(), PlatformError> {
        if !open_clipboard() {
            return Err(PlatformError::Failed("the clipboard is busy".into()));
        }
        let entries = std::mem::take(&mut self.entries);
        if unsafe { EmptyClipboard() } == 0 {
            unsafe { CloseClipboard() };
            self.entries = entries;
            return Err(PlatformError::Failed("the clipboard could not be emptied".into()));
        }
        let failed =
            put_back(entries, |format, handle| !unsafe { SetClipboardData(format, handle) }.is_null(), mark_unrecorded);
        unsafe { CloseClipboard() };
        if failed.is_empty() {
            Ok(())
        } else {
            Err(PlatformError::Failed(format!("clipboard formats could not be restored: {failed:?}")))
        }
    }
}

#[cfg(test)]
mod tests {
    use windows_sys::Win32::System::Memory::{GlobalAlloc, GMEM_MOVEABLE};

    use super::*;

    /// `collect` over a clipboard that lists text (13), a format without data (49200) and
    /// HTML (49300). The user's own clipboard is not touched.
    fn collected(duplicate: impl Fn(u32, HANDLE) -> HANDLE) -> Result<ClipboardSnapshot, PlatformError> {
        let next = |format| match format {
            0 => 13,
            13 => 49200,
            49200 => 49300,
            _ => 0,
        };
        let data = |format| if format == 49200 { std::ptr::null_mut() } else { 1 as HANDLE };
        collect(next, data, duplicate)
    }

    #[test]
    fn a_listed_format_without_data_does_not_keep_the_others_from_being_kept() {
        let snapshot = collected(|_, _| unsafe { GlobalAlloc(GMEM_MOVEABLE, 4) }).unwrap();
        assert_eq!(snapshot.entries.iter().map(|e| e.format).collect::<Vec<_>>(), [13, 49300]);
    }

    #[test]
    fn data_that_cannot_be_copied_is_not_given_up_silently() {
        assert!(collected(|_, _| std::ptr::null_mut()).is_err());
    }

    #[test]
    fn what_goes_back_is_marked_not_to_be_recorded_again() {
        let entry = |format| Entry { format, handle: unsafe { GlobalAlloc(GMEM_MOVEABLE, 4) } };
        let marked = std::cell::Cell::new(false);
        let failed = put_back(vec![entry(13), entry(49300)], |format, _| format != 49300, || marked.set(true));
        assert_eq!(failed, [49300]);
        assert!(marked.get());
        // Nothing was there: the clipboard stays empty, without even a mark.
        marked.set(false);
        assert!(put_back(vec![], |_, _| true, || marked.set(true)).is_empty());
        assert!(!marked.get());
    }
}

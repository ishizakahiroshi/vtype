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
        snapshot.restore()?;
    }
    pressed.map(|()| copied)
}

impl ClipboardSnapshot {
    pub fn capture() -> Result<ClipboardSnapshot, PlatformError> {
        if !open_clipboard() {
            return Err(PlatformError::Failed("the clipboard is busy".into()));
        }
        let result = (|| {
            let mut entries = Vec::new();
            let mut format = 0;
            loop {
                format = unsafe { EnumClipboardFormats(format) };
                if format == 0 {
                    break;
                }
                let source = unsafe { GetClipboardData(format) };
                if source.is_null() {
                    return Err(PlatformError::Failed(format!("clipboard format {format} has no copyable data")));
                }
                let duplicated = unsafe { OleDuplicateData(source, format as u16, 0) };
                if duplicated.is_null() {
                    return Err(PlatformError::Failed(format!("clipboard format {format} could not be copied")));
                }
                entries.push(Entry { format, handle: duplicated });
            }
            Ok(ClipboardSnapshot { entries })
        })();
        unsafe { CloseClipboard() };
        result
    }

    pub fn restore(mut self) -> Result<(), PlatformError> {
        if !open_clipboard() {
            return Err(PlatformError::Failed("the clipboard is busy".into()));
        }
        let entries = std::mem::take(&mut self.entries);
        let mut failed = Vec::new();
        if unsafe { EmptyClipboard() } == 0 {
            unsafe { CloseClipboard() };
            self.entries = entries;
            return Err(PlatformError::Failed("the clipboard could not be emptied".into()));
        }
        for entry in entries {
            if unsafe { SetClipboardData(entry.format, entry.handle) }.is_null() {
                failed.push(entry.format);
                free_entry(&entry);
            }
        }
        unsafe { CloseClipboard() };
        if failed.is_empty() {
            Ok(())
        } else {
            Err(PlatformError::Failed(format!("clipboard formats could not be restored: {failed:?}")))
        }
    }
}

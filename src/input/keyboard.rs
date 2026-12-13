use std::time::{Duration, Instant};

use unicode_segmentation::UnicodeSegmentation;
use windows::Win32::Foundation::{HANDLE, HGLOBAL, HWND};
use windows::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, GetClipboardData, OpenClipboard, SetClipboardData,
};
use windows::Win32::System::Memory::{GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalUnlock};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT, KEYEVENTF_KEYUP,
    KEYEVENTF_UNICODE, SendInput, VIRTUAL_KEY, VK_BACK, VK_CONTROL, VK_LWIN, VK_MENU, VK_RETURN,
    VK_RWIN, VK_SHIFT, VK_V,
};

use crate::config::TypingMode;
use crate::log_warn;
use crate::win_util::from_wide_ptr;

const CF_UNICODETEXT: u32 = 13;
const CHUNK_CHAR_LIMIT: usize = 32;

/// Computes `(grapheme_backspaces_needed, utf8_suffix_to_append)` to transform `previous` into `current`.
pub fn compute_delta<'a>(previous: &str, current: &'a str) -> (usize, &'a str) {
    if previous == current {
        return (0, "");
    }

    let prev_g: Vec<(usize, &str)> = previous.grapheme_indices(true).collect();
    let curr_g: Vec<(usize, &str)> = current.grapheme_indices(true).collect();

    let min_len = prev_g.len().min(curr_g.len());
    let mut common_g = 0usize;
    while common_g < min_len && prev_g[common_g].1 == curr_g[common_g].1 {
        common_g += 1;
    }

    let backspaces = prev_g.len() - common_g;
    let byte_offset = if common_g == curr_g.len() {
        current.len()
    } else {
        curr_g[common_g].0
    };

    (backspaces, &current[byte_offset..])
}

pub trait TextSink {
    fn send_backspaces(&self, count: usize) -> Result<(), String>;
    fn send_text(
        &self,
        text: &str,
        use_clipboard: bool,
        clipboard_threshold: usize,
    ) -> Result<(), String>;
}

pub struct Win32TextSink;

impl TextSink for Win32TextSink {
    fn send_backspaces(&self, count: usize) -> Result<(), String> {
        if count == 0 {
            return Ok(());
        }
        wait_for_modifiers_released(Duration::from_millis(250));

        let mut remaining = count;
        while remaining > 0 {
            let batch = remaining.min(CHUNK_CHAR_LIMIT);
            let mut inputs = Vec::with_capacity(batch * 2);
            for _ in 0..batch {
                inputs.push(vk_input(VK_BACK, false));
                inputs.push(vk_input(VK_BACK, true));
            }
            send_inputs_checked(&inputs)?;
            remaining -= batch;
            if remaining > 0 {
                std::thread::sleep(Duration::from_millis(1));
            }
        }
        Ok(())
    }

    fn send_text(
        &self,
        text: &str,
        use_clipboard: bool,
        clipboard_threshold: usize,
    ) -> Result<(), String> {
        if text.is_empty() {
            return Ok(());
        }
        wait_for_modifiers_released(Duration::from_millis(250));

        if use_clipboard && text.chars().count() >= clipboard_threshold {
            if try_paste_via_clipboard(text).is_ok() {
                return Ok(());
            }
        }

        // Send in small chunks so Electron/browser/terminal targets never drop events
        let mut chunk = Vec::with_capacity(CHUNK_CHAR_LIMIT * 2);
        let mut count_in_chunk = 0usize;

        for ch in text.chars() {
            if ch == '\r' {
                continue;
            }
            if ch == '\n' {
                chunk.push(vk_input(VK_RETURN, false));
                chunk.push(vk_input(VK_RETURN, true));
            } else {
                let mut utf16 = [0u16; 2];
                for &unit in ch.encode_utf16(&mut utf16).iter() {
                    chunk.push(unicode_input(unit, false));
                    chunk.push(unicode_input(unit, true));
                }
            }
            count_in_chunk += 1;

            if count_in_chunk >= CHUNK_CHAR_LIMIT {
                send_inputs_checked(&chunk)?;
                chunk.clear();
                count_in_chunk = 0;
                std::thread::sleep(Duration::from_millis(1));
            }
        }

        if !chunk.is_empty() {
            send_inputs_checked(&chunk)?;
        }

        Ok(())
    }
}

pub struct KeyboardInjector<S: TextSink = Win32TextSink> {
    sink: S,
    current_utterance: String,
}

impl Default for KeyboardInjector<Win32TextSink> {
    fn default() -> Self {
        Self::new(Win32TextSink)
    }
}

impl<S: TextSink> KeyboardInjector<S> {
    pub fn new(sink: S) -> Self {
        Self {
            sink,
            current_utterance: String::new(),
        }
    }

    pub fn reset(&mut self) {
        self.current_utterance.clear();
    }

    pub fn process_streaming_text(&mut self, new_text: &str, mode: TypingMode) -> Result<(), String> {
        if new_text.is_empty() {
            return Ok(());
        }

        if mode == TypingMode::SentenceBySentence {
            self.current_utterance.clear();
            self.current_utterance.push_str(new_text);
            return Ok(());
        }

        let (backspaces, suffix) = compute_delta(&self.current_utterance, new_text);
        if backspaces == 0 && suffix.is_empty() {
            return Ok(());
        }

        if backspaces > 0 {
            self.sink.send_backspaces(backspaces)?;
        }
        if !suffix.is_empty() {
            self.sink.send_text(suffix, false, usize::MAX)?;
        }

        self.current_utterance.clear();
        self.current_utterance.push_str(new_text);
        Ok(())
    }

    pub fn finalize_utterance(
        &mut self,
        final_text: Option<&str>,
        mode: TypingMode,
        add_trailing_space: bool,
        use_clipboard: bool,
        clipboard_threshold: usize,
    ) -> Result<(), String> {
        let res = match mode {
            TypingMode::SentenceBySentence => {
                let candidate = final_text
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .unwrap_or_else(|| self.current_utterance.trim());

                if !candidate.is_empty() {
                    let mut to_send = candidate.to_string();
                    if add_trailing_space && !to_send.ends_with(' ') {
                        to_send.push(' ');
                    }
                    self.sink
                        .send_text(&to_send, use_clipboard, clipboard_threshold)?;
                }
                Ok(())
            }
            TypingMode::RealtimeDelta => {
                // Apply any trailing tokens from final_text that weren't in last interim update
                if let Some(ft) = final_text.map(str::trim).filter(|s| !s.is_empty()) {
                    let (backspaces, suffix) = compute_delta(&self.current_utterance, ft);
                    if backspaces > 0 {
                        self.sink.send_backspaces(backspaces)?;
                    }
                    if !suffix.is_empty() {
                        self.sink.send_text(suffix, false, usize::MAX)?;
                    }
                    self.current_utterance.clear();
                    self.current_utterance.push_str(ft);
                }

                if !self.current_utterance.is_empty()
                    && add_trailing_space
                    && !self.current_utterance.ends_with(' ')
                {
                    self.sink.send_text(" ", false, usize::MAX)?;
                }
                Ok(())
            }
        };

        self.current_utterance.clear();
        res
    }
}

fn vk_input(vk: VIRTUAL_KEY, key_up: bool) -> INPUT {
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: vk,
                wScan: 0,
                dwFlags: if key_up {
                    KEYEVENTF_KEYUP
                } else {
                    Default::default()
                },
                time: 0,
                dwExtraInfo: 0,
            },
        },
    }
}

fn unicode_input(scan: u16, key_up: bool) -> INPUT {
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: VIRTUAL_KEY(0),
                wScan: scan,
                dwFlags: if key_up {
                    KEYEVENTF_UNICODE | KEYEVENTF_KEYUP
                } else {
                    KEYEVENTF_UNICODE
                },
                time: 0,
                dwExtraInfo: 0,
            },
        },
    }
}

fn send_inputs_checked(inputs: &[INPUT]) -> Result<(), String> {
    if inputs.is_empty() {
        return Ok(());
    }
    let sent = unsafe { SendInput(inputs, std::mem::size_of::<INPUT>() as i32) };
    if sent == 0 {
        let err = crate::win_util::last_win32_error_code();
        let msg = format!(
            "Cannot inject keystrokes into active window (SendInput returned 0, Win32={err}; target may be elevated/UIPI protected)"
        );
        log_warn!("{msg}");
        return Err(msg);
    }
    Ok(())
}

/// Prevents hotkey modifier bleed (`Win`/`Alt`/`Ctrl`/`Shift` held while stopping dictation).
fn wait_for_modifiers_released(timeout: Duration) {
    let modifier_vks = [VK_LWIN, VK_RWIN, VK_MENU, VK_CONTROL, VK_SHIFT];
    let deadline = Instant::now() + timeout;

    while Instant::now() < deadline {
        let any_down = modifier_vks
            .iter()
            .any(|&vk| unsafe { (GetAsyncKeyState(vk.0 as i32) as u16 & 0x8000) != 0 });
        if !any_down {
            return;
        }
        std::thread::sleep(Duration::from_millis(8));
    }
}

fn try_paste_via_clipboard(text: &str) -> Result<(), String> {
    unsafe {
        if OpenClipboard(HWND::default()).is_err() {
            return Err("OpenClipboard failed".to_string());
        }

        let prev_text = read_clipboard_unicode_locked();
        let set_res = write_clipboard_unicode_locked(text);
        let _ = CloseClipboard();
        set_res?;

        let paste_inputs = [
            vk_input(VK_CONTROL, false),
            vk_input(VK_V, false),
            vk_input(VK_V, true),
            vk_input(VK_CONTROL, true),
        ];
        let send_res = send_inputs_checked(&paste_inputs);

        // Give target app a brief moment to read CF_UNICODETEXT before restoring
        std::thread::sleep(Duration::from_millis(80));

        if let Some(prev) = prev_text {
            if OpenClipboard(HWND::default()).is_ok() {
                let _ = write_clipboard_unicode_locked(&prev);
                let _ = CloseClipboard();
            }
        }

        send_res
    }
}

unsafe fn read_clipboard_unicode_locked() -> Option<String> {
    let handle = unsafe { GetClipboardData(CF_UNICODETEXT) }.ok()?;
    let hmem = HGLOBAL(handle.0);
    let ptr = unsafe { GlobalLock(hmem) } as *const u16;
    if ptr.is_null() {
        return None;
    }
    let text = unsafe { from_wide_ptr(ptr) };
    let _ = unsafe { GlobalUnlock(hmem) };
    Some(text)
}

unsafe fn write_clipboard_unicode_locked(text: &str) -> Result<(), String> {
    let _ = unsafe { EmptyClipboard() };
    let wide: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
    let bytes = wide.len() * std::mem::size_of::<u16>();

    let hmem = unsafe { GlobalAlloc(GMEM_MOVEABLE, bytes) }
        .map_err(|e| format!("GlobalAlloc failed: {e}"))?;
    let ptr = unsafe { GlobalLock(hmem) } as *mut u16;
    if ptr.is_null() {
        return Err("GlobalLock failed".to_string());
    }
    unsafe {
        std::ptr::copy_nonoverlapping(wide.as_ptr(), ptr, wide.len());
        let _ = GlobalUnlock(hmem);
        SetClipboardData(CF_UNICODETEXT, HANDLE(hmem.0))
            .map_err(|e| format!("SetClipboardData failed: {e}"))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    #[derive(Default)]
    struct MockSink {
        ops: RefCell<Vec<String>>,
    }

    impl MockSink {
        fn take(&self) -> Vec<String> {
            std::mem::take(&mut *self.ops.borrow_mut())
        }
    }

    impl TextSink for MockSink {
        fn send_backspaces(&self, count: usize) -> Result<(), String> {
            self.ops.borrow_mut().push(format!("BS:{count}"));
            Ok(())
        }

        fn send_text(&self, text: &str, _: bool, _: usize) -> Result<(), String> {
            self.ops.borrow_mut().push(format!("TXT:{text}"));
            Ok(())
        }
    }

    #[test]
    fn compute_delta_handles_ascii_turkish_cjk_and_combining() {
        assert_eq!(compute_delta("hello", "hello world"), (0, " world"));
        assert_eq!(compute_delta("merhabaa", "merhaba"), (1, ""));
        // Combining accent = 1 grapheme cluster
        assert_eq!(compute_delta("e\u{0301}a", "e\u{0301}b"), (1, "b"));
        // Turkish + emoji
        assert_eq!(compute_delta("ğüşöç🚀a", "ğüşöç🚀b"), (1, "b"));
        assert_eq!(compute_delta("你好世界", "你好中国"), (2, "中国"));
    }

    #[test]
    fn realtime_finalize_flushes_missing_tail_tokens() {
        let mut inj = KeyboardInjector::new(MockSink::default());
        inj.process_streaming_text("hello wor", TypingMode::RealtimeDelta)
            .unwrap();
        inj.finalize_utterance(
            Some("hello world"),
            TypingMode::RealtimeDelta,
            true,
            false,
            100,
        )
        .unwrap();

        assert_eq!(
            inj.sink.take(),
            vec!["TXT:hello wor", "TXT:ld", "TXT: "]
        );
    }

    #[test]
    fn sentence_mode_buffers_until_finalize() {
        let mut inj = KeyboardInjector::new(MockSink::default());
        inj.process_streaming_text("first", TypingMode::SentenceBySentence)
            .unwrap();
        inj.process_streaming_text("first second", TypingMode::SentenceBySentence)
            .unwrap();
        assert!(inj.sink.take().is_empty());

        inj.finalize_utterance(None, TypingMode::SentenceBySentence, true, false, 100)
            .unwrap();
        assert_eq!(inj.sink.take(), vec!["TXT:first second "]);
    }
}

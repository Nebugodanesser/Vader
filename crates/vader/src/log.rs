//! Boot log: session lines for diagnostics plus an append-only `vader.log`
//! on the ESP, mirrored to QEMU's debug console.

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use crate::esp;

/// Persistent log file on the ESP.
pub const LOG_PATH: &str = "\\EFI\\VADER\\vader.log";
/// Maximum size of the persistent log; older lines are dropped first.
const MAX_LOG_BYTES: usize = 32 * 1024;
/// Maximum number of lines kept in memory for the diagnostics screen.
const MAX_SESSION_LINES: usize = 200;

static mut SESSION: Vec<String> = Vec::new();
static mut WARNED: bool = false;
static mut WRITE_ERROR: Option<String> = None;

fn session() -> &'static mut Vec<String> {
    // SAFETY: Vader is single-threaded and only logs from the boot thread.
    unsafe { &mut *core::ptr::addr_of_mut!(SESSION) }
}

fn warned() -> &'static mut bool {
    // SAFETY: Vader is single-threaded.
    unsafe { &mut *core::ptr::addr_of_mut!(WARNED) }
}

fn write_error_slot() -> &'static mut Option<String> {
    // SAFETY: Vader is single-threaded.
    unsafe { &mut *core::ptr::addr_of_mut!(WRITE_ERROR) }
}

/// True when the last attempt to persist a log line failed.
pub fn write_error() -> bool {
    write_error_slot().is_some()
}

fn push_session(message: &str) {
    let entry = format!("[{}] {message}", timestamp());
    let lines = session();
    lines.push(entry);
    if lines.len() > MAX_SESSION_LINES {
        let drop = lines.len() - MAX_SESSION_LINES;
        lines.drain(..drop);
    }
}

/// Write one byte to QEMU's debug console (port 0xe9) for early diagnostics.
pub fn debug_byte(byte: u8) {
    // SAFETY: port I/O is available to UEFI applications on x86_64.
    unsafe {
        core::arch::asm!("out dx, al", in("dx") 0xe9u16, in("al") byte, options(nomem, nostack));
    }
}

/// Write a debug line to QEMU's debug console without touching the ESP.
pub fn debug_line(line: &str) {
    for byte in line.bytes() {
        debug_byte(byte);
    }
    debug_byte(b'\n');
}

fn timestamp() -> String {
    match uefi::runtime::get_time() {
        Ok(time) => format!(
            "{:04}-{:02}-{:02} {:02}:{:02}:{:02}",
            time.year(),
            time.month(),
            time.day(),
            time.hour(),
            time.minute(),
            time.second()
        ),
        Err(_) => String::from("----/--/-- --:--:--"),
    }
}

/// Record a timestamped boot-log line in memory, on the ESP and on debugcon.
pub fn line(message: &str) {
    let entry = format!("[{}] {message}", timestamp());
    {
        let lines = session();
        lines.push(entry.clone());
        if lines.len() > MAX_SESSION_LINES {
            let drop = lines.len() - MAX_SESSION_LINES;
            lines.drain(..drop);
        }
    }
    debug_line(&entry);

    let mut file_line = Vec::with_capacity(entry.len() + 1);
    file_line.extend_from_slice(entry.as_bytes());
    file_line.push(b'\n');
    match esp::append_file(LOG_PATH, &file_line, MAX_LOG_BYTES) {
        Ok(()) => *write_error_slot() = None,
        Err(err) => {
            let first = !*warned();
            *write_error_slot() = Some(err.clone());
            if first {
                *warned() = true;
                push_session(&format!("log: persistent file unavailable ({err})"));
                debug_line(&format!("vader: persistent boot log unavailable: {err}"));
            }
        }
    }
}

/// Copy of the current session's log lines for the diagnostics screen.
pub fn session_lines() -> Vec<String> {
    session().clone()
}

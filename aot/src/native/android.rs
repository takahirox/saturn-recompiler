//! JNI supplies checked direct buffers and retains ownership of both descriptors.
use super::*;
use std::{
    ffi::{c_char, CStr},
    os::fd::FromRawFd,
    slice,
};
fn dup(fd: i32) -> Result<File> {
    let fd = unsafe { libc::dup(fd) };
    if fd < 0 {
        return Err("Invalid file descriptor");
    }
    Ok(unsafe { File::from_raw_fd(fd) })
}
#[no_mangle]
extern "C" fn orbit_cancel(stop: bool) {
    cancel(stop)
}
#[no_mangle]
extern "C" fn orbit_stage() -> u32 {
    stage()
}
#[no_mangle]
extern "C" fn orbit_close() {
    let _ = close();
}
#[no_mangle]
extern "C" fn orbit_flush() -> bool {
    flush().is_ok()
}
#[no_mangle]
unsafe extern "C" fn orbit_open(
    fd: i32,
    bios: i32,
    dir: *const c_char,
    inspect: bool,
    err: *mut u8,
) -> i32 {
    let result = (|| {
        let mut rom = Vec::new();
        if bios >= 0 {
            dup(bios)?
                .take(524289)
                .read_to_end(&mut rom)
                .map_err(|_| "BIOS read error")?;
            if rom.len() != 524288 {
                return Err("Select a 512 KiB BIOS");
            }
        }
        let path = Path::new(
            CStr::from_ptr(dir)
                .to_str()
                .map_err(|_| "Cache directory")?,
        );
        open(dup(fd)?, &rom, path, inspect)
    })();
    if let Err(s) = result {
        std::ptr::copy_nonoverlapping(s.as_ptr(), err, s.len().min(126));
        return -1;
    }
    0
}
#[no_mangle]
unsafe extern "C" fn orbit_field(f: u32, pad: u32, pcm: *mut i16) -> u32 {
    field(f, pad, slice::from_raw_parts_mut(pcm, SAMPLES))
}
#[no_mangle]
unsafe extern "C" fn orbit_snapshot(out: *mut u8) {
    snapshot(slice::from_raw_parts_mut(out, VIDEO_SIZE))
}
#[no_mangle]
unsafe extern "C" fn orbit_draw(data: *const u8, out: *mut u32) -> u32 {
    draw(
        slice::from_raw_parts(data, VIDEO_SIZE),
        slice::from_raw_parts_mut(out, PIXELS),
    )
}
#[no_mangle]
extern "C" fn orbit_stat(index: usize) -> u32 {
    match index {
        0..=4 | 9 | 16 | 192..=194 | 198 | 224 | 226 => stat(index),
        _ => 0,
    }
}

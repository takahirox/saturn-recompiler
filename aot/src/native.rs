//! Native execution on the calling CPU thread. Only complete video snapshots
//! and PCM leave that thread. The render thread keeps its own field history.
use crate::{arm64::Code, *};
use hmac::{Hmac, Mac};
use sha2::Sha256;
use std::{
    cell::RefCell,
    fs::{self, File, OpenOptions},
    io::{Read, Seek, Write},
    os::unix::fs::{DirBuilderExt, OpenOptionsExt},
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, AtomicU32, Ordering::Relaxed},
};

pub const VIDEO_SIZE: usize = VIDEO_BYTES;
pub const PIXELS: usize = 704 * 512;
pub const SAMPLES: usize = 735 * 2;
static CANCEL: AtomicBool = AtomicBool::new(false);
static STAGE: AtomicU32 = AtomicU32::new(0);
type Result<T> = std::result::Result<T, &'static str>;
struct Session {
    code: Code,
    save: PathBuf,
    revision: u32,
}
thread_local! {
    static SESSION:RefCell<Option<Session>>=const{RefCell::new(None)};
}
pub fn cancel(stop: bool) {
    CANCEL.store(stop, Relaxed);
    if !stop {
        STAGE.store(1, Relaxed);
    }
}
pub fn stage() -> u32 {
    STAGE.load(Relaxed)
}

fn advance(code: &Code, f: u32, pad: u32) {
    input(pad, 0);
    with(|m| {
        let run = |m: &mut Machine, cpu, budget, line| {
            let p = prepare_on(m, cpu, budget, line, f);
            if p != 0 {
                unsafe { code.run(m, false) }
            }
        };
        for y in 0..263 {
            let (steps, budget) = if m.slave { (16, 106) } else { (1, 1700) };
            for j in 0..steps {
                let line = if j == 0 { y } else { 263 };
                run(m, 0, budget, line);
                run(m, 1, budget, line);
            }
            run(m, 2, 716, y);
            if m.audio.fx.pending {
                unsafe { code.run(m, true) };
                m.finish_fx()
            }
            run(m, 3, 850, y);
            if m.error != 0 {
                break;
            }
        }
    });
}

// Only use private, app-owned storage. Authenticate before mapping any bytes.
// The key is intentionally separate from the disposable machine-code files.
fn local_key(dir: &Path) -> std::io::Result<[u8; 32]> {
    let path = dir.join("native.key");
    let mut key = [0; 32];
    if !path.exists() {
        File::open("/dev/urandom")?.read_exact(&mut key)?;
        OpenOptions::new()
            .create_new(true)
            .write(true)
            .mode(0o600)
            .open(path)?
            .write_all(&key)?;
    } else {
        File::open(path)?.read_exact(&mut key)?;
    }
    Ok(key)
}
fn replace(path: &Path, data: &[u8]) -> std::io::Result<()> {
    let mut nonce = [0; 8];
    File::open("/dev/urandom")?.read_exact(&mut nonce)?;
    let tmp = path.with_extension(format!("{:016x}.tmp", u64::from_le_bytes(nonce)));
    let mut file = OpenOptions::new()
        .create_new(true)
        .write(true)
        .mode(0o600)
        .open(&tmp)?;
    let result = file
        .write_all(data)
        .and_then(|_| file.sync_all())
        .and_then(|_| fs::rename(&tmp, path));
    if result.is_err() {
        let _ = fs::remove_file(tmp);
    }
    result
}
type Tag = Hmac<Sha256>;
fn cached(path: &Path, mut tag: Tag) -> Option<Vec<u8>> {
    if fs::metadata(path).ok()?.len() > 144 * 1024 * 1024 {
        return None;
    }
    let mut raw = fs::read(path).ok()?;
    let n = raw.len().checked_sub(32)?;
    tag.update(&raw[..n]);
    tag.verify_slice(&raw[n..]).ok()?;
    raw.truncate(n);
    (!raw.is_empty()).then_some(raw)
}
fn compile(mut file: File, rom: &[u8], dir: &Path, inspect: bool) -> Result<bool> {
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(dir)
        .map_err(|_| "Cannot create private directory")?;
    let cache = dir.join("arm64");
    fs::create_dir_all(&cache).map_err(|_| "Cannot create cache")?;
    let secret = local_key(dir).map_err(|_| "Cannot open local cache key")?;
    let mut hit = true;
    let mut reopen = || -> Result<()> {
        SYSTEM.with_borrow_mut(|m| *m = None);
        file.rewind()
            .map_err(|_| "A seekable local file is required")?;
        let disc = disc::Disc::open(Box::new(file.try_clone().map_err(|_| "Cannot read disc")?))?;
        let m =
            UNITS.with_borrow(|u| Machine::with_units(disc, rom, u32::from(!rom.is_empty()), u))?;
        SYSTEM.with_borrow_mut(|s| *s = Some(Box::new(m)));
        Ok(())
    };
    reopen()?;
    for pass in 0..=4 {
        if CANCEL.load(Relaxed) {
            return Err("Stopped");
        }
        STAGE.store(10 + pass, Relaxed);
        let (key, count) = with(|m| {
            (
                m.p.key,
                m.p.count() + m.p.audio_bytes / 2 + 2 + m.p.dsp.len() * 256,
            )
        });
        let name: String = key.iter().map(|b| format!("{b:02x}")).collect();
        let id = format!(
            "arm-v3-{}-{inspect}-{pass}-{count}-{name}",
            env!("CARGO_PKG_VERSION")
        );
        let path = cache.join(format!("{id}.aot"));
        let mut tag = Tag::new_from_slice(&secret).unwrap();
        tag.update(id.as_bytes());
        let saved = cached(&path, tag.clone());
        let miss = saved.is_none();
        let mut raw = match saved {
            Some(raw) => raw,
            None => {
                hit = false;
                let mut raw = with(|m| Code::compile(&m.p))?;
                raw.push(1);
                raw
            }
        };
        let more = raw.pop() == Some(1);
        // The table covers every CPU, DSP and FX entry for this exact pass.
        let code = unsafe { Code::load(&raw, count)? };
        let mut again = false;
        if inspect && more && pass < 4 {
            STAGE.store(20 + pass, Relaxed);
            let mut limit = [480, 576, 1024, 1210][pass as usize];
            if limit >= 1024 && stat(239) != 0 {
                limit = 1210
            }
            let mut f = 0;
            while f < limit && !CANCEL.load(Relaxed) {
                advance(&code, f, 0);
                f += 1;
                if stat(0) != 0 {
                    break;
                }
                if f % 16 == 0 && inspect_effects() >= 2 {
                    limit = 1210
                }
            }
            again = inspect_loader();
            reopen()?;
        }
        if CANCEL.load(Relaxed) {
            return Err("Stopped");
        }
        if miss {
            raw.push(u8::from(again));
            tag.update(&raw);
            raw.extend_from_slice(&tag.finalize().into_bytes());
            replace(&path, &raw).map_err(|_| "Cannot save native code")?;
        }
        if !again {
            let save = dir.join("internal.bkr");
            if save.exists() {
                let b = fs::read(&save).map_err(|_| "Cannot read backup RAM")?;
                if b.len() != 65536 {
                    return Err("Invalid backup RAM length");
                }
                with(|m| m.ram[BUP..BUP + 65536].copy_from_slice(&b));
            }
            SESSION.with_borrow_mut(|s| {
                *s = Some(Session {
                    code,
                    save,
                    revision: stat(226),
                })
            });
            return Ok(hit);
        }
    }
    Err("Too many compiler passes")
}
/// Analyze a local disc and install its native image for this thread.
///
/// # Safety
/// The directory and its authentication key must be private to the app.
/// Never use removable media, a disc folder or an untrusted cache directory.
pub unsafe fn open(file: File, rom: &[u8], dir: &Path, inspect: bool) -> Result<bool> {
    close()?;
    let result = compile(file, rom, dir, inspect || !rom.is_empty());
    finish_loader();
    match result {
        Ok(hit) => STAGE.store(if hit { 31 } else { 30 }, Relaxed),
        Err(_) => SYSTEM.with_borrow_mut(|m| *m = None),
    }
    result
}
pub fn flush() -> Result<()> {
    SESSION.with_borrow_mut(|s| {
        if let Some(s) = s {
            let revision = stat(226);
            if revision != s.revision {
                with(|m| replace(&s.save, &m.ram[BUP..BUP + 65536]))
                    .map_err(|_| "Cannot save backup RAM")?;
                s.revision = revision;
            }
        }
        Ok(())
    })
}
pub fn close() -> Result<()> {
    let result = flush();
    SESSION.with_borrow_mut(|s| *s = None);
    SYSTEM.with_borrow_mut(|m| *m = None);
    finish_loader();
    result
}
pub fn field(f: u32, pad: u32, pcm: &mut [i16]) -> u32 {
    SESSION.with_borrow(|s| advance(&s.as_ref().unwrap().code, f, pad));
    with(|m| {
        let n = pcm.len().min(m.audio.pcm.len());
        pcm[..n].copy_from_slice(&m.audio.pcm[..n]);
        pcm[n..].fill(0);
        m.error
    })
}
pub fn snapshot(out: &mut [u8]) {
    with(|m| {
        out.copy_from_slice(unsafe { std::slice::from_raw_parts(m.video_ptr(), VIDEO_BYTES) });
        out[0x1813f9] = 1;
    })
}
pub fn draw(data: &[u8], out: &mut [u32]) -> u32 {
    video::draw_native(data, out)
}

#[cfg(target_os = "android")]
mod android;

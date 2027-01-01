//! SDL owns the UI thread. The CPU sends bounded, immutable snapshots to a
//! separate raster thread. A slow display may skip video, never CPU fields.
use orbit_aot::{native::*, stat};
use sdl2::{
    audio::AudioSpecDesired,
    event::{Event, WindowEvent},
    keyboard::Scancode as Key,
    pixels::PixelFormatEnum,
    rect::Rect,
};
use sha2::{Digest, Sha256};
use std::{
    env,
    fs::{self, File},
    path::PathBuf,
    sync::{
        atomic::{AtomicBool, AtomicU32, Ordering::Relaxed},
        mpsc::{channel, sync_channel},
        Arc,
    },
    thread,
    time::{Duration, Instant},
};
type Result<T> = std::result::Result<T, String>;
// SDL drains audio in device-sized chunks. A new picture can therefore
// arrive much earlier than the 735-sample interval between guest fields.
// Smooth that jitter without sleeping in the input or audio paths.
const BUFFERED_FIELDS: u32 = 3;
const PCM_BYTES: u32 = (SAMPLES * std::mem::size_of::<i16>()) as u32;
const FIELD_TIME: Duration = Duration::from_nanos(16_666_667);

#[derive(Default)]
struct Presentation {
    next: Option<Instant>,
}
impl Presentation {
    fn due(&self, now: Instant) -> bool {
        self.next.is_none_or(|at| now >= at)
    }
    fn submitted(&mut self, now: Instant) {
        // Keep phase across small delays. After a stall recover at most
        // a quarter field, so queued pictures cannot arrive back to back.
        let late = now.saturating_duration_since(self.next.unwrap_or(now));
        self.next = Some(now + FIELD_TIME - late.min(FIELD_TIME / 4));
    }
}

#[test]
fn presentation_tracks_the_audio_period_and_recovers_after_stalls() {
    let mut clock = Presentation::default();
    let t = Instant::now();
    assert!(clock.due(t));
    clock.submitted(t);
    assert!(!clock.due(t + Duration::from_millis(12)));
    assert!(clock.due(t + FIELD_TIME));
    clock.submitted(t + Duration::from_millis(20));
    assert!(clock.due(t + FIELD_TIME * 2));
    for delay in [FIELD_TIME - Duration::from_millis(1), FIELD_TIME * 3] {
        let now = clock.next.unwrap() + delay;
        clock.submitted(now);
        assert!(!clock.due(now + Duration::from_millis(12)));
        assert!(clock.due(now + Duration::from_millis(13)));
    }
}

#[derive(Default)]
struct Controls {
    pad: AtomicU32,
    taps: AtomicU32,
    paused: AtomicBool,
    stop: AtomicBool,
}
struct Options {
    disc: PathBuf,
    bios: Option<PathBuf>,
    frames: u32,
    headless: bool,
    start: u32,
}
#[cfg(target_os = "macos")]
fn choose(prompt: &str) -> Option<PathBuf> {
    let script = format!("POSIX path of (choose file with prompt \"{prompt}\")");
    let out = std::process::Command::new("/usr/bin/osascript")
        .args(["-e", &script])
        .output()
        .ok()?;
    out.status
        .success()
        .then(|| PathBuf::from(String::from_utf8_lossy(&out.stdout).trim_end()))
}
fn options() -> Result<Option<Options>> {
    let mut args = env::args_os().skip(1);
    let mut opts = Options {
        disc: PathBuf::new(),
        bios: None,
        frames: 0,
        headless: false,
        start: u32::MAX,
    };
    while let Some(a) = args.next() {
        if a == "--bios" {
            opts.bios = Some(args.next().ok_or("Missing BIOS path")?.into())
        } else if a == "--headless" {
            opts.headless = true
        } else if a == "--frames" || a == "--start-at" {
            let n = args
                .next()
                .ok_or("Missing number")?
                .to_string_lossy()
                .parse()
                .map_err(|_| "Invalid field number")?;
            if a == "--frames" {
                opts.frames = n
            } else {
                opts.start = n
            }
        } else if a == "--help" {
            println!("saturn DISC [--bios FILE] [--frames N] [--headless] [--start-at FIELD]");
            return Ok(None);
        } else if opts.disc.as_os_str().is_empty() {
            opts.disc = a.into()
        } else {
            return Err("Select one CHD, ISO or raw track".into());
        }
    }
    if opts.disc.as_os_str().is_empty() {
        #[cfg(target_os = "macos")]
        {
            let Some(disc) = choose("Open a Saturn disc (CHD, ISO or raw data track)") else {
                return Ok(None);
            };
            opts.disc = disc;
            opts.bios = choose("Choose a 512 KiB BIOS or cancel for direct boot");
        }
        #[cfg(not(target_os = "macos"))]
        return Err("Supply a disc path".into());
    }
    if opts.headless && opts.frames == 0 {
        opts.frames = 120
    }
    Ok(Some(opts))
}
fn launch(o: &Options) -> Result<bool> {
    let file = File::open(&o.disc).map_err(|e| e.to_string())?;
    let mut rom = Vec::new();
    if let Some(b) = &o.bios {
        if fs::metadata(b).map_err(|e| e.to_string())?.len() != 524288 {
            return Err("Select a 512 KiB BIOS".into());
        }
        rom = fs::read(b).map_err(|e| e.to_string())?;
    }
    let home = PathBuf::from(env::var_os("HOME").ok_or("Missing home directory")?);
    let dir = if cfg!(target_os = "macos") {
        home.join("Library/Application Support/Saturn AOT")
    } else {
        home.join(".local/share/saturn-aot")
    };
    let t = Instant::now();
    // This path is under the local user's home. Disc selection cannot change it.
    let hit = unsafe { open(file, &rom, &dir, false) }?;
    if env::var_os("SATURN_PARALLEL_AUDIO").is_some() {
        parallel_audio()?;
    }
    println!(
        "ARM64 · {} blocks · {} · {:.2}s",
        stat(9),
        if hit { "cached" } else { "compiled" },
        t.elapsed().as_secs_f32()
    );
    Ok(hit)
}
fn step(o: &Options, f: u32, pad: u32, pcm: &mut [i16]) -> Result<()> {
    let pressed = if f >= o.start && f - o.start < 5 {
        2048
    } else {
        0
    };
    let error = field(f, pad | pressed, pcm);
    if error != 0 {
        return Err(format!(
            "Stopped {error} at field {f} · CPU {} · PC {:08x}/{:08x}",
            stat(13),
            stat(1),
            stat(2)
        ));
    }
    if f % 120 == 119 {
        flush()?
    }
    Ok(())
}
fn headless(o: Options) -> Result<()> {
    launch(&o)?;
    let mut snap = vec![0; VIDEO_SIZE];
    let mut pixels = vec![0; PIXELS];
    let mut pcm = [0; SAMPLES];
    let mut peak = 0;
    let mut dims = 0;
    let mut changes = 0;
    let mut prev = 0;
    let mut elapsed = Vec::new();
    let verify = env::var_os("SATURN_VERIFY").is_some();
    let mut digest = Sha256::new();
    for f in 0..o.frames {
        let t = Instant::now();
        step(&o, f, 0, &mut pcm)?;
        snapshot(&mut snap);
        dims = draw(&snap, &mut pixels);
        elapsed.push(t.elapsed().as_micros());
        if verify {
            for i in (1..=4).chain(16..64).chain(192..195).chain(200..224) {
                digest.update(stat(i).to_le_bytes());
            }
            for v in pcm {
                digest.update(v.to_le_bytes());
            }
            digest.update(dims.to_le_bytes());
            let count = ((dims >> 16) * (dims & 65535)) as usize;
            digest.update(rgba(&pixels[..count]));
            if (f + 1) % 60 == 0 || f + 1 == o.frames {
                println!("check {} {:x}", f + 1, digest.finalize_reset());
            }
        }
        peak = peak.max(pcm.iter().map(|v| v.unsigned_abs()).max().unwrap());
        let hash = pixels
            .iter()
            .step_by(101)
            .fold(0u32, |a, b| a.rotate_left(3) ^ b);
        changes += u32::from(hash != prev);
        prev = hash;
    }
    elapsed.sort_unstable();
    println!("{} fields · {}x{} · {changes} changes · peak {peak} · CPU+video median {} us p95 {} us · PC {:08x}/{:08x} · sound fault {}",o.frames,dims>>16,dims&65535,elapsed[elapsed.len()/2],elapsed[elapsed.len()*95/100],stat(1),stat(2),stat(193));
    close()?;
    Ok(())
}
fn rgba(pixels: &[u32]) -> &[u8] {
    // The ARM64 players use little-endian RGBA words.
    unsafe { std::slice::from_raw_parts(pixels.as_ptr().cast(), std::mem::size_of_val(pixels)) }
}
#[cfg(target_os = "macos")]
struct MetalView(sdl2::sys::SDL_MetalView);
#[cfg(target_os = "macos")]
impl Drop for MetalView {
    fn drop(&mut self) {
        unsafe { sdl2::sys::SDL_Metal_DestroyView(self.0) }
    }
}
#[cfg(target_os = "macos")]
fn metal(window: &sdl2::video::Window) -> Option<(MetalView, gpu::Display)> {
    if std::env::var_os("SATURN_SOFTWARE").is_some() {
        return None;
    }
    // Create and destroy SDL's view on the UI thread. The render worker
    // owns its surface and is joined before this guard leaves scope.
    unsafe {
        let view = sdl2::sys::SDL_Metal_CreateView(window.raw());
        if view.is_null() {
            return None;
        }
        let guard = MetalView(view);
        let layer = sdl2::sys::SDL_Metal_GetLayer(view);
        if layer.is_null() {
            return None;
        }
        match gpu::Display::new(wgpu::SurfaceTargetUnsafe::CoreAnimationLayer(layer)) {
            Ok(display) => Some((guard, display)),
            Err(e) => {
                eprintln!("Metal unavailable: {e}");
                None
            }
        }
    }
}
struct Frame {
    data: Vec<u8>,
    slot: usize,
    pixels: Vec<u32>,
    dirty: u32,
    dims: u32,
}
fn drawable(window: &sdl2::video::Window) -> u32 {
    let (w, h) = window.drawable_size();
    (w.min(65535) << 16) | h.min(65535)
}
fn player(o: Options) -> Result<()> {
    let sdl = sdl2::init()?;
    let video = sdl.video()?;
    let mut window = video
        .window("Saturn AOT · Opening disc", 960, 720)
        .position_centered()
        .resizable()
        .allow_highdpi()
        .build()
        .map_err(|e| e.to_string())?;
    #[cfg(target_os = "macos")]
    let (_view, mut gpu) = match metal(&window) {
        Some((view, display)) => (Some(view), Some(display)),
        None => (None, None),
    };
    #[cfg(not(target_os = "macos"))]
    let mut gpu: Option<gpu::Display> = None;
    let accelerated = gpu.is_some();
    let mut canvas = if accelerated {
        None
    } else {
        Some(
            window
                .clone()
                .into_canvas()
                .build()
                .map_err(|e| e.to_string())?,
        )
    };
    let textures = canvas.as_ref().map(|c| c.texture_creator());
    let mut texture = textures
        .as_ref()
        .map(|t| t.create_texture_streaming(PixelFormatEnum::RGBA32, 704, 512))
        .transpose()
        .map_err(|e| e.to_string())?;
    let size = Arc::new(AtomicU32::new(drawable(&window)));
    let extent = size.clone();
    let audio = sdl.audio()?.open_queue::<i16, _>(
        None,
        &AudioSpecDesired {
            freq: Some(44100),
            channels: Some(2),
            samples: Some(512),
        },
    )?;
    let mut events = sdl.event_pump()?;
    let controls = Arc::new(Controls::default());
    let keys = controls.clone();
    let (offer, free) = sync_channel(3);
    let (submit, video_in) = sync_channel::<Frame>(2);
    let (output, ready) = sync_channel(2);
    // SDL already queues several fields. Wait for the UI to accept
    // each packet before sampling input and submitting the next picture.
    let (sound, samples) = sync_channel(0);
    let (done, result) = channel();
    for slot in 0..3 {
        offer
            .send(Frame {
                data: vec![0; VIDEO_SIZE],
                pixels: vec![0; if accelerated { 0 } else { PIXELS }],
                slot,
                dirty: 0,
                dims: 0,
            })
            .unwrap();
    }
    let render = thread::spawn(move || {
        let mut clock = Presentation::default();
        let mut presented = 0;
        let mut composed = 0;
        let mut received = 0u64;
        for mut frame in video_in {
            received += 1;
            if let Some(g) = gpu.as_mut() {
                let wh = extent.load(Relaxed);
                match g.present(
                    &frame.data,
                    frame.dirty,
                    wh >> 16,
                    wh & 65535,
                    gpu::Timing::Deadline(clock.next),
                ) {
                    Ok(Some(shader)) => {
                        presented += 1;
                        composed += u32::from(shader);
                        if presented >= BUFFERED_FIELDS {
                            clock.submitted(Instant::now())
                        }
                        frame.dims = 1;
                    }
                    Ok(None) => frame.dims = 0,
                    Err(e) => {
                        let _ = output.send(Err(e));
                        break;
                    }
                }
            } else {
                frame.dims = draw(&frame.data, &mut frame.pixels);
            }
            if output.send(Ok(frame)).is_err() {
                break;
            }
        }
        if let Some(gpu) = gpu {
            let stats = gpu.stats;
            println!("Metal: {composed} GPU fields / {presented} submissions / {received} snapshots · {} occluded, {} timed out, {} outdated",stats.occluded,stats.timeout,stats.resized);
        }
    });
    let automated = o.frames != 0;
    let cpu = thread::spawn(move || {
        let run = || -> Result<()> {
            launch(&o)?;
            let mut f = 0;
            while !keys.stop.load(Relaxed) && (o.frames == 0 || f < o.frames) {
                if keys.paused.load(Relaxed) {
                    flush()?;
                    thread::sleep(Duration::from_millis(10));
                    continue;
                }
                let mut pcm = [0; SAMPLES];
                step(
                    &o,
                    f,
                    keys.pad.load(Relaxed) | keys.taps.swap(0, Relaxed),
                    &mut pcm,
                )?;
                if let Ok(mut buffer) = free.try_recv() {
                    buffer.dirty = publish(buffer.slot, &mut buffer.data);
                    if submit.send(buffer).is_err() {
                        break;
                    }
                }
                if sound.send(pcm).is_err() {
                    break;
                }
                f += 1;
            }
            println!("Executed {f} fields · PC {:08x}/{:08x}", stat(1), stat(2));
            Ok(())
        };
        let status = run().and(close().map_err(String::from));
        let _ = done.send(status);
    });
    let ui = (|| -> Result<()> {
        let mut last = Instant::now() - Duration::from_secs(1);
        let mut count = 0;
        let mut playing = false;
        let mut presentation = Presentation::default();
        let mut completed = None;
        let mut total = 0;
        let mut queued = 0;
        let mut last_feed = Instant::now();
        let mapping = [
            (Key::Return, 2048),
            (Key::Up, 4096),
            (Key::Down, 8192),
            (Key::Left, 16384),
            (Key::Right, 32768),
            (Key::Z, 1024),
            (Key::X, 256),
            (Key::C, 512),
            (Key::A, 64),
            (Key::S, 32),
            (Key::D, 16),
            (Key::Q, 8),
            (Key::W, 128),
        ];
        loop {
            for event in events.poll_iter() {
                match event {
                    Event::Quit { .. }
                    | Event::KeyDown {
                        scancode: Some(Key::Escape),
                        ..
                    } => return Ok(()),
                    Event::KeyDown {
                        scancode: Some(Key::Space),
                        repeat: false,
                        ..
                    } => {
                        controls.paused.fetch_xor(true, Relaxed);
                    }
                    Event::KeyDown {
                        scancode: Some(Key::F11),
                        repeat: false,
                        ..
                    } => {
                        use sdl2::video::FullscreenType;
                        let next = if window.fullscreen_state() == FullscreenType::Off {
                            FullscreenType::Desktop
                        } else {
                            FullscreenType::Off
                        };
                        window.set_fullscreen(next)?;
                    }
                    Event::KeyDown {
                        scancode: Some(key),
                        repeat: false,
                        ..
                    } if !controls.paused.load(Relaxed) => {
                        if let Some((_, bit)) = mapping.iter().find(|(k, _)| *k == key) {
                            controls.taps.fetch_or(*bit, Relaxed);
                        }
                    }
                    Event::Window {
                        win_event: WindowEvent::FocusLost,
                        ..
                    } if !automated => controls.paused.store(true, Relaxed),
                    _ => {}
                }
            }
            let mut pad = 0;
            for (key, bit) in mapping {
                if events.keyboard_state().is_scancode_pressed(key) {
                    pad |= bit
                }
            }
            controls.pad.store(pad, Relaxed);
            let paused = controls.paused.load(Relaxed);
            if paused {
                presentation = Presentation::default();
                last_feed = Instant::now();
            }
            if paused && playing {
                audio.pause();
                playing = false
            }
            if !paused {
                while audio.size() < BUFFERED_FIELDS * PCM_BYTES {
                    let Ok(data) = samples.try_recv() else { break };
                    audio.queue_audio(&data)?;
                    queued += 1;
                    last_feed = Instant::now();
                }
                if !playing && (audio.size() >= 2 * PCM_BYTES || completed.is_some()) {
                    audio.resume();
                    playing = true
                }
            }
            if accelerated {
                size.store(drawable(&window), Relaxed);
            }
            let now = Instant::now();
            if let Some(buffer) = presentation
                .due(now)
                .then(|| ready.try_recv().ok())
                .flatten()
            {
                // Publish the first pictures while filling the audio queue.
                // Starting the clock on picture one can exhaust all three
                // snapshot buffers before playback reaches steady state.
                let buffer = buffer?;
                if buffer.dims == 0 {
                    let _ = offer.send(buffer);
                    continue;
                }
                if let (Some(canvas), Some(texture)) = (canvas.as_mut(), texture.as_mut()) {
                    if total + 1 >= BUFFERED_FIELDS {
                        presentation.submitted(now);
                    }
                    let dims = buffer.dims;
                    let (w, h) = (dims >> 16, dims & 65535);
                    let rect = Rect::new(0, 0, w, h);
                    let bytes = rgba(&buffer.pixels[..(w * h) as usize]);
                    texture
                        .update(rect, bytes, w as usize * 4)
                        .map_err(|e| e.to_string())?;
                    let (a, b) = canvas.output_size()?;
                    let width = a.min(b * 4 / 3);
                    let height = b.min(a * 3 / 4);
                    canvas.clear();
                    canvas.copy(
                        texture,
                        rect,
                        Rect::new(
                            ((a - width) / 2) as i32,
                            ((b - height) / 2) as i32,
                            width,
                            height,
                        ),
                    )?;
                    canvas.present();
                }
                let _ = offer.send(buffer);
                count += 1;
                total += 1;
            }
            if last.elapsed() >= Duration::from_secs(1) {
                let label = match stage() {
                    10..=14 => format!("Compiling ARM64 · pass {}", stage() - 9),
                    20..=24 => format!("Inspecting boot · pass {}", stage() - 19),
                    30 | 31 if paused => "Paused · Space to resume".into(),
                    30 | 31 => format!("{count} FPS · Enter to start · Space to pause"),
                    _ => "Analyzing disc".into(),
                };
                window
                    .set_title(&format!("Saturn AOT · {label}"))
                    .map_err(|e| e.to_string())?;
                count = 0;
                last = Instant::now();
            }
            if let Ok(status) = result.try_recv() {
                completed = Some(status)
            }
            if !paused
                && playing
                && audio.size() > 0
                && last_feed.elapsed() > Duration::from_secs(2)
            {
                return Err("Audio device stopped consuming samples".into());
            }
            if completed.is_some() && render.is_finished() && (audio.size() == 0 || paused) {
                println!("Presented {total} frames · queued {queued} audio packets");
                return completed.take().unwrap();
            }
            thread::sleep(Duration::from_millis(1));
        }
    })();
    controls.stop.store(true, Relaxed);
    cancel(true);
    drop((samples, ready, offer));
    cpu.join().map_err(|_| "CPU thread failed")?;
    render.join().map_err(|_| "Video thread failed")?;
    ui
}
fn main() {
    let result = options().and_then(|o| match o {
        Some(o) if o.headless => headless(o),
        Some(o) => player(o),
        None => Ok(()),
    });
    if let Err(e) = result {
        eprintln!("{e}");
        if !env::args_os().any(|a| a == "--headless" || a == "--frames") {
            let _ = sdl2::messagebox::show_simple_message_box(
                sdl2::messagebox::MessageBoxFlag::ERROR,
                "Saturn AOT",
                &e,
                None,
            );
        }
        std::process::exit(1)
    }
}

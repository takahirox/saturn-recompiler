#![cfg(all(target_arch = "aarch64", unix))]
use orbit_aot::{mread, mwrite, native::*, read, stat, write};
use std::{
    fs::{self, File},
    path::PathBuf,
};
#[test]
fn fixtures() {
    let root = PathBuf::from("../build/aot");
    for script in ["fixture.py", "native_fixture.py"] {
        assert!(std::process::Command::new("python3")
            .current_dir("..")
            .arg(format!("aot/tests/{script}"))
            .status()
            .unwrap()
            .success());
    }
    let temp = std::env::temp_dir().join(format!("saturn-test-{}", std::process::id()));
    use std::os::unix::fs::DirBuilderExt;
    fs::DirBuilder::new().mode(0o700).create(&temp).unwrap();
    for name in [
        "branch",
        "sum",
        "cache",
        "handoff",
        "capture",
        "colors",
        "backup",
        "loader",
        "dsp",
        "dspio",
        "effects",
        "audio",
        "pad-signal",
    ] {
        eprintln!("Testing {name}");
        let path = root.join(format!("{name}.iso"));
        let inspect = matches!(name, "dsp" | "dspio" | "loader" | "effects");
        for warm in [false, true] {
            assert_eq!(
                unsafe { open(File::open(&path).unwrap(), &[], &temp, inspect) }.unwrap(),
                warm
            );
            if matches!(name, "effects" | "audio") {
                let b = fs::read(&path).unwrap();
                for i in (0..512).step_by(4) {
                    let off = 20 * 2048 + i;
                    write(
                        0x25a00000 + i as u32,
                        u32::from_be_bytes(b[off..off + 4].try_into().unwrap()),
                        4,
                    )
                }
                write(0x2010001f, 6, 1);
                mwrite(0x100400, 0x20f, 2);
            }
            if name == "dspio" {
                for off in [24, 28, 32, 36] {
                    write(0x25890000 + off, if off == 24 { 512 } else { 0 }, 2)
                }
            }
            let mut pcm = [0; SAMPLES];
            for f in 0..8 {
                if f == 1 && name == "effects" {
                    for i in 0..16 {
                        write(0x25a04000 + 2 * i, 0x2000, 2)
                    }
                    for (off, v) in [
                        (2, 0x4000),
                        (6, 16),
                        (8, 31),
                        (12, 256),
                        (20, 7),
                        (22, 255),
                        (0x700, 0x4000),
                        (0, 0x1820),
                    ] {
                        write(0x25b00000 + off, v, 2)
                    }
                }
                assert_eq!(field(f, 0, &mut pcm), 0);
            }
            match name {
                "branch" => assert_eq!(stat(16), 4),
                "sum" => assert_eq!(read(0x6004100, 4), 0x1a987290),
                "handoff" => {
                    assert_eq!(stat(16), 8192);
                    assert_eq!(read(0x06004100, 4), 8192);
                    assert_eq!(read(0x06004104, 4), 8192);
                    assert!(stat(4) > 0);
                }
                "capture" | "cache" => {
                    assert_eq!(stat(16), 42);
                    assert!(stat(4) > 0)
                }
                "loader" => assert_eq!(stat(16), 42),
                "dsp" => assert_eq!(read(0x6009000, 4), 42),
                "dspio" => assert_eq!(read(0x5e00200, 4), 0x41000096),
                "effects" => assert!(pcm.as_chunks::<2>().0.iter().all(|s| *s == [4096, 0])),
                "audio" => {
                    assert_eq!(stat(193), 0);
                    assert_eq!(mread(0x180, 4), 42);
                    assert_eq!(mread(0x184, 4), 0x80000000)
                }
                "colors" => {
                    let mut data = vec![0; VIDEO_SIZE];
                    let mut frame = vec![0; PIXELS];
                    snapshot(&mut data);
                    assert_eq!(draw(&data, &mut frame), 320 << 16 | 224);
                    assert_eq!(frame[0], 0xff0000ff);
                    assert_eq!(frame[640], 0xffff0000);
                }
                "pad-signal" => {
                    let mut data = vec![0; VIDEO_SIZE];
                    let mut frame = vec![0; PIXELS];
                    for (f, pad, color) in [
                        (8, 0, 0xffff0000),
                        (9, 2048, 0xff0000ff),
                        (10, 0, 0xffff0000),
                    ] {
                        assert_eq!(field(f, pad, &mut pcm), 0);
                        assert_eq!(pcm.iter().map(|v| v.unsigned_abs()).max(), Some(1024));
                        snapshot(&mut data);
                        draw(&data, &mut frame);
                        assert_eq!(frame[0], color);
                    }
                }
                "backup" => {
                    flush().unwrap();
                    assert_eq!(fs::read(temp.join("internal.bkr")).unwrap()[0x401], 42)
                }
                _ => unreachable!(),
            }
            close().unwrap();
        }
        if name == "pad-signal" {
            let mut reference = Vec::new();
            for parallel in [false, true] {
                assert!(unsafe { open(File::open(&path).unwrap(), &[], &temp, false) }.unwrap());
                if parallel {
                    parallel_audio().unwrap();
                }
                let mut slots = vec![vec![0; VIDEO_SIZE]; 3];
                let mut full = vec![0; VIDEO_SIZE];
                let mut pcm = [0; SAMPLES];
                for f in 0..48 {
                    assert_eq!(
                        field(f, if (f / 4) % 2 == 0 { 0 } else { 2048 }, &mut pcm),
                        0
                    );
                    assert!(parallel_audio().is_err());
                    let state = (stat(1), stat(2), stat(192), stat(193), stat(194), pcm);
                    if parallel {
                        assert_eq!(reference[f as usize], state)
                    } else {
                        reference.push(state);
                    }
                    if f % 5 == 0 {
                        continue;
                    }
                    let slot = [0, 2, 0, 1, 1, 2][f as usize % 6];
                    let data = &mut slots[slot];
                    publish(slot, data);
                    snapshot(&mut full);
                    assert!(
                        data[..0x80000] == full[..0x80000] && data[0x100000..] == full[0x100000..]
                    );
                }
                close().unwrap();
            }
        }
        if name == "branch" {
            let cached = fs::read_dir(temp.join("arm64"))
                .unwrap()
                .next()
                .unwrap()
                .unwrap()
                .path();
            let mut b = fs::read(&cached).unwrap();
            b[2] ^= 1;
            fs::write(cached, b).unwrap();
            assert!(!unsafe { open(File::open(&path).unwrap(), &[], &temp, false) }.unwrap());
            close().unwrap();
        }
    }
    fs::remove_dir_all(&temp).unwrap();
}

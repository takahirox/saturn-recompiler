//! Look for a failed block in a data track. Never print or save the code.
//! Feed a single probe.mjs DIAG=1 run on standard input.
use orbit_aot::disc::Disc;
use std::io::{self, BufRead};

fn main() {
    let path = std::env::args_os().nth(1).expect("media file");
    let mut d = Disc::open(Box::new(std::fs::File::open(path).unwrap())).unwrap();
    let info = d.boot().unwrap();
    let mut sector = [0; 2048];
    d.sector(16, &mut sector).unwrap();
    let count = u32::from_le_bytes(sector[80..84].try_into().unwrap());
    assert!((17..=450000).contains(&count));
    let diag = io::stdin()
        .lock()
        .lines()
        .map_while(Result::ok)
        .find(|line| line.starts_with("diag "))
        .expect("missing DIAG record");
    let needle = diag
        .split_whitespace()
        .skip(2)
        .take(5)
        .flat_map(|s| u32::from_str_radix(s, 16).unwrap().to_be_bytes())
        .collect::<Vec<_>>();
    assert_eq!(needle.len(), 20);
    let mut found = [0; 5];
    let mut window = [0u8; 2048 + 19];
    for lba in 0..count {
        d.sector(lba, &mut sector).unwrap();
        window[19..].copy_from_slice(&sector);
        for start in if lba == 0 { 19..2048 } else { 0..2048 } {
            if window[start..start + 4] != needle[..4] {
                continue;
            }
            for (i, hits) in found.iter_mut().enumerate() {
                let n = 4 * (i + 1);
                if window[start..start + n] != needle[..n] {
                    break;
                }
                *hits += 1;
                if n == 20 && *hits <= 3 {
                    let at = lba * 2048 + start as u32 - 19;
                    let file = info.files.iter().enumerate().find(|(_, (_, base, size))| {
                        at / 2048 >= *base && at - base * 2048 < *size
                    });
                    println!(
                        "match sector {} file index {:?}",
                        at / 2048,
                        file.map(|(i, _)| i)
                    );
                }
            }
        }
        window.copy_within(2048.., 0);
    }
    // Include all complete prefixes at the end of the last sector.
    for start in 0..19 {
        for (i, hits) in found.iter_mut().enumerate() {
            let n = 4 * (i + 1);
            if start + n > 19 || window[start..start + n] != needle[..n] {
                break;
            }
            *hits += 1;
        }
    }
    println!("{count} sectors, exact prefix counts (4, 8, 12, 16, 20 bytes) {found:?}");
}

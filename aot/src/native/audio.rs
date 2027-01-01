//! Native transport for the same ordered event stream used by the Wasm
//! audio worker. Reads, interrupt observations and end-of-field are fences.
use super::*;
use crate::channel::{
    sound_connect, sound_create, sound_finish, sound_packet, sound_result, ASYNC, END, READ,
};
use std::sync::mpsc::{sync_channel, Receiver, SyncSender};
use std::thread::{Builder, JoinHandle};

struct Batch {
    end: u32,
    kind: u32,
    events: Vec<[u32; 4]>,
}
struct Output {
    cpu: Cpu,
    pcm: Vec<i16>,
    fault: u32,
    peak: u32,
    samples: u64,
    missing: bool,
    starts: u32,
    direct: u32,
    interrupts: u32,
}
type Reply = (u32, Option<Box<Output>>);
pub(crate) struct Sound {
    send: Option<SyncSender<Batch>>,
    reply: Receiver<Reply>,
    out: Option<Box<Output>>,
    thread: Option<JoinHandle<()>>,
}
impl Drop for Sound {
    fn drop(&mut self) {
        self.send.take();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}
impl Sound {
    pub fn start(code: Arc<Code>) -> Result<()> {
        let (blocks, drivers, fx) = with(|m| {
            (
                m.p.count(),
                m.p.drivers
                    .iter()
                    .map(|d| d.image.clone())
                    .collect::<Vec<_>>(),
                m.p.effects.clone(),
            )
        });
        let (send, jobs) = sync_channel::<Batch>(32);
        let (result, reply) = sync_channel(1);
        let thread = Builder::new()
            .name("Saturn audio".into())
            .spawn(move || {
                sound_create(blocks);
                with(|m| {
                    for d in drivers {
                        m.p.add_driver(d)
                    }
                    m.p.effects = fx;
                });
                sound_connect(0);
                let mut first = true;
                let mut line = 0;
                while let Ok(b) = jobs.recv() {
                    if first {
                        line = 0
                    }
                    if line > b.end || b.end > LINES {
                        break;
                    }
                    with(|m| m.port.events[..b.events.len()].copy_from_slice(&b.events));
                    sound_packet(b.events.len(), first);
                    with(|m| {
                        for y in line..b.end {
                            if prepare_on(m, 2, SOUND_CYCLES, y, 0) != 0 {
                                unsafe { code.run(m, false) }
                            }
                            if m.audio.fx.pending {
                                unsafe { code.run(m, true) };
                                m.finish_fx()
                            }
                        }
                    });
                    line = b.end;
                    first = b.kind == END;
                    if b.kind != ASYNC {
                        let stamp = sound_result(line, b.kind == READ);
                        let out = first.then(|| {
                            with(|m| {
                                Box::new(Output {
                                    cpu: m.cpus[2].clone(),
                                    pcm: m.audio.pcm.clone(),
                                    fault: m.fault68,
                                    peak: m.audio.peak,
                                    samples: m.audio.fx.samples,
                                    missing: m.audio.fx.missing,
                                    starts: m.audio.starts,
                                    direct: m.audio.direct_peak,
                                    interrupts: m.audio.interrupts,
                                })
                            })
                        });
                        if result.send((stamp, out)).is_err() {
                            break;
                        }
                    } else {
                        // Apply events at the trailing boundary before replacing the batch.
                        with(|m| m.consume(line));
                    }
                }
            })
            .map_err(|_| "Cannot start audio thread")?;
        sound_connect(8);
        with(|m| {
            m.port.native = Some(Sound {
                send: Some(send),
                reply,
                out: None,
                thread: Some(thread),
            })
        });
        Ok(())
    }
    pub fn publish(&mut self, kind: u32, end: u32, events: &[[u32; 4]]) -> u32 {
        if self
            .send
            .as_ref()
            .unwrap()
            .send(Batch {
                kind,
                end,
                events: events.to_vec(),
            })
            .is_err()
        {
            return 0;
        }
        if kind == ASYNC {
            return 0;
        }
        let Ok((value, out)) = self.reply.recv() else {
            return 0;
        };
        self.out = out;
        value
    }
    pub fn finish() {
        sound_finish();
        with(|m| {
            let Some(out) = m.port.native.as_mut().unwrap().out.take() else {
                m.error = 9;
                return;
            };
            m.cpus[2] = out.cpu;
            m.audio.pcm = out.pcm;
            m.fault68 = out.fault;
            m.audio.peak = out.peak;
            m.audio.fx.samples = out.samples;
            m.audio.fx.missing = out.missing;
            m.audio.starts = out.starts;
            m.audio.direct_peak = out.direct;
            m.audio.interrupts = out.interrupts;
        })
    }
}

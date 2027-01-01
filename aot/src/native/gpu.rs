//! Native presentation of the same integer VDP2 program as the Web player.
//! Compose at guest resolution. Only the final texture sample scales to the
//! device, with no readback on the presentation path.
use crate::{machine::page_runs, video};
use pollster::block_on;
use std::sync::{
    atomic::{AtomicBool, Ordering::Relaxed},
    Arc,
};
use wgpu::*;

const FORMAT: TextureFormat = TextureFormat::Rgba8Unorm;
fn pipeline(device: &Device, source: &'static str, format: TextureFormat) -> RenderPipeline {
    let module = device.create_shader_module(ShaderModuleDescriptor {
        label: None,
        source: ShaderSource::Wgsl(source.into()),
    });
    device.create_render_pipeline(&RenderPipelineDescriptor {
        label: None,
        layout: None,
        vertex: VertexState {
            module: &module,
            entry_point: Some("vertex"),
            buffers: &[],
            compilation_options: Default::default(),
        },
        primitive: Default::default(),
        multisample: Default::default(),
        depth_stencil: None,
        fragment: Some(FragmentState {
            module: &module,
            entry_point: Some("fragment"),
            targets: &[Some(format.into())],
            compilation_options: Default::default(),
        }),
        multiview_mask: None,
        cache: None,
    })
}
fn pass(
    encoder: &mut CommandEncoder,
    view: &TextureView,
    pipe: &RenderPipeline,
    bindings: &BindGroup,
    viewport: Option<(u32, u32)>,
) {
    let mut pass = encoder.begin_render_pass(&RenderPassDescriptor {
        color_attachments: &[Some(RenderPassColorAttachment {
            view,
            depth_slice: None,
            resolve_target: None,
            ops: Operations {
                load: LoadOp::Clear(Color::BLACK),
                store: StoreOp::Store,
            },
        })],
        ..Default::default()
    });
    if let Some((w, h)) = viewport {
        let (x, y) = (w.min(h * 4 / 3), h.min(w * 3 / 4));
        pass.set_viewport(
            ((w - x) / 2) as f32,
            ((h - y) / 2) as f32,
            x as f32,
            y as f32,
            0.,
            1.,
        );
    }
    pass.set_pipeline(pipe);
    pass.set_bind_group(0, bindings, &[]);
    pass.draw(0..3, 0..1);
}
struct Target {
    texture: Texture,
    view: TextureView,
    input: BindGroup,
}
struct Composer {
    device: Device,
    queue: Queue,
    compose: RenderPipeline,
    scale: RenderPipeline,
    resources: BindGroup,
    buffers: [Buffer; 3],
    sampler: Sampler,
    target: Option<Target>,
    dirty: u32,
    failed: Arc<AtomicBool>,
}
fn adapter(instance: &Instance, surface: Option<&Surface<'_>>) -> Result<Adapter, String> {
    block_on(instance.request_adapter(&RequestAdapterOptions {
        compatible_surface: surface,
        ..Default::default()
    }))
    .map_err(|e| e.to_string())
}
impl Composer {
    fn new(adapter: &Adapter, format: TextureFormat) -> Result<Self, String> {
        let (device, queue) = block_on(adapter.request_device(&DeviceDescriptor::default()))
            .map_err(|e| e.to_string())?;
        let failed = Arc::new(AtomicBool::new(false));
        let failure = failed.clone();
        device.on_uncaptured_error(Arc::new(move |e: Error| {
            failure.store(true, Relaxed);
            eprintln!("GPU: {e}")
        }));
        let failure = failed.clone();
        device.set_device_lost_callback(move |_, _| failure.store(true, Relaxed));
        let guard = device.push_error_scope(ErrorFilter::Validation);
        let compose = pipeline(&device, include_str!("../../web/saturn.wgsl"), FORMAT);
        let scale = pipeline(&device, include_str!("scale.wgsl"), format);
        if let Some(e) = block_on(guard.pop()) {
            return Err(e.to_string());
        }
        let buffers = [704 * 512 * 4 + 16, 704 * 512 * 2, 524288].map(|size| {
            device.create_buffer(&BufferDescriptor {
                label: None,
                size,
                usage: BufferUsages::STORAGE | BufferUsages::COPY_DST,
                mapped_at_creation: false,
            })
        });
        let resources = device.create_bind_group(&BindGroupDescriptor {
            label: None,
            layout: &compose.get_bind_group_layout(0),
            entries: &[0, 1, 2].map(|binding| BindGroupEntry {
                binding,
                resource: buffers[binding as usize].as_entire_binding(),
            }),
        });
        let sampler = device.create_sampler(&SamplerDescriptor {
            mag_filter: FilterMode::Linear,
            min_filter: FilterMode::Linear,
            ..Default::default()
        });
        Ok(Self {
            device,
            queue,
            compose,
            scale,
            resources,
            buffers,
            sampler,
            target: None,
            dirty: u32::MAX,
            failed,
        })
    }
    fn target(&self, width: u32, height: u32) -> Target {
        let texture = self.device.create_texture(&TextureDescriptor {
            label: None,
            size: Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: TextureDimension::D2,
            format: FORMAT,
            usage: TextureUsages::RENDER_ATTACHMENT
                | TextureUsages::TEXTURE_BINDING
                | TextureUsages::COPY_SRC,
            view_formats: &[],
            texture_binding_view_dimension: None,
        });
        let view = texture.create_view(&Default::default());
        let input = self.device.create_bind_group(&BindGroupDescriptor {
            label: None,
            layout: &self.scale.get_bind_group_layout(0),
            entries: &[
                BindGroupEntry {
                    binding: 0,
                    resource: BindingResource::TextureView(&view),
                },
                BindGroupEntry {
                    binding: 1,
                    resource: BindingResource::Sampler(&self.sampler),
                },
            ],
        });
        Target {
            texture,
            view,
            input,
        }
    }
    fn encode(&mut self, encoder: &mut CommandEncoder, data: &[u8], dirty: u32) -> bool {
        self.dirty |= dirty;
        video::prepare_gpu(data, |size, info, sprites| {
            let (w, h) = (size >> 16, size & 65535);
            let [packet, plot, bg] = &self.buffers;
            // SAFETY: u16 and u32 slices have no padding. Native targets
            // and the WGSL storage protocol are both little endian.
            let words = unsafe {
                std::slice::from_raw_parts(info.as_ptr().cast(), std::mem::size_of_val(info))
            };
            if sprites.is_empty() {
                self.queue
                    .write_buffer(packet, 0, &(w as u64).to_le_bytes());
                self.queue.write_buffer(packet, 16, words);
            } else {
                self.queue.write_buffer(packet, 0, words);
                let bytes = unsafe {
                    std::slice::from_raw_parts(
                        sprites.as_ptr().cast(),
                        std::mem::size_of_val(sprites),
                    )
                };
                self.queue.write_buffer(plot, 0, bytes);
                page_runs(std::mem::take(&mut self.dirty), |r| {
                    self.queue.write_buffer(
                        bg,
                        r.start as u64,
                        &data[0x100000 + r.start..0x100000 + r.end],
                    )
                });
            }
            if self
                .target
                .as_ref()
                .is_none_or(|t| t.texture.width() != w || t.texture.height() != h)
            {
                self.target = Some(self.target(w, h));
            }
            pass(
                encoder,
                &self.target.as_ref().unwrap().view,
                &self.compose,
                &self.resources,
                None,
            );
            !sprites.is_empty()
        })
    }
}
pub enum Timing {
    /// SDL uses the audio queue for CPU backpressure and an independent
    /// presentation clock. Overlap rendering with the wait until vsync.
    Deadline(Option<std::time::Instant>),
    /// Android paces at input sampling time. Absorb the measured variation
    /// between that deadline and the completion of the GPU submission.
    Elapsed(i64),
}
#[derive(Default)]
pub struct SurfaceStats {
    pub occluded: u64,
    pub timeout: u64,
    pub resized: u64,
}
pub struct Display {
    pub stats: SurfaceStats,
    surface: Surface<'static>,
    config: SurfaceConfiguration,
    composer: Composer,
    resize: bool,
    peak: u64,
}
impl Display {
    /// # Safety
    /// Keep the underlying Metal layer or ANativeWindow alive through Drop.
    pub unsafe fn new(target: SurfaceTargetUnsafe) -> Result<Self, String> {
        let instance = Instance::default();
        let surface = instance
            .create_surface_unsafe(target)
            .map_err(|e| e.to_string())?;
        let adapter = adapter(&instance, Some(&surface))?;
        let mut config = surface
            .get_default_config(&adapter, 320, 224)
            .ok_or("No GPU surface")?;
        config.format = surface
            .get_capabilities(&adapter)
            .formats
            .into_iter()
            .find(|f| matches!(f, TextureFormat::Bgra8Unorm | TextureFormat::Rgba8Unorm))
            .ok_or("No unorm surface")?;
        let composer = Composer::new(&adapter, config.format)?;
        Ok(Self {
            stats: SurfaceStats::default(),
            surface,
            config,
            composer,
            resize: true,
            peak: 0,
        })
    }
    /// None indicates an unavailable drawable. The boolean reports whether
    /// VDP2 was composed by the shader.
    pub fn present(
        &mut self,
        data: &[u8],
        dirty: u32,
        w: u32,
        h: u32,
        timing: Timing,
    ) -> Result<Option<bool>, String> {
        if data.len() != super::VIDEO_SIZE {
            return Err("Invalid snapshot size".into());
        }
        let start = std::time::Instant::now();
        let c = &mut self.composer;
        if c.failed.load(Relaxed) {
            return Err("GPU device error".into());
        }
        c.dirty |= dirty;
        if w < 2 || h < 2 {
            return Ok(None);
        }
        if self.resize || self.config.width != w || self.config.height != h {
            self.config.width = w;
            self.config.height = h;
            self.surface.configure(&c.device, &self.config);
            self.resize = false;
        }
        let surface = match self.surface.get_current_texture() {
            CurrentSurfaceTexture::Success(t) => t,
            CurrentSurfaceTexture::Suboptimal(t) => {
                self.resize = true;
                t
            }
            CurrentSurfaceTexture::Outdated => {
                self.stats.resized += 1;
                self.resize = true;
                return Ok(None);
            }
            CurrentSurfaceTexture::Occluded => {
                self.stats.occluded += 1;
                return Ok(None);
            }
            CurrentSurfaceTexture::Timeout => {
                self.stats.timeout += 1;
                return Ok(None);
            }
            _ => return Err("Surface lost".into()),
        };
        let view = surface.texture.create_view(&Default::default());
        let mut encoder = c.device.create_command_encoder(&Default::default());
        let gpu = c.encode(&mut encoder, data, 0);
        pass(
            &mut encoder,
            &view,
            &c.scale,
            &c.target.as_ref().unwrap().input,
            Some((w, h)),
        );
        c.queue.submit([encoder.finish()]);
        // Match the Web presentation clock. Absorb small timing variations
        // after GPU submission, while the GPU is already working on the image.
        match timing {
            Timing::Deadline(Some(due)) => {
                // Long relative sleeps on macOS can be coalesced by several
                // milliseconds. Leave a short final sleep without spinning.
                let left = due.saturating_duration_since(std::time::Instant::now());
                if left > std::time::Duration::from_millis(5) {
                    std::thread::sleep(left.mul_f32(0.75));
                }
                let left = due.saturating_duration_since(std::time::Instant::now());
                if !left.is_zero() {
                    std::thread::sleep(left);
                }
            }
            Timing::Elapsed(lag) if lag >= 0 => {
                let elapsed = lag as u64 + start.elapsed().as_nanos() as u64;
                self.peak = elapsed
                    .max(self.peak.saturating_sub(83_333))
                    .min(25_000_000);
                let wait = self.peak.saturating_sub(elapsed).min(15_000_000);
                if wait > 0 {
                    std::thread::sleep(std::time::Duration::from_nanos(wait));
                }
            }
            _ => {
                self.peak = 0;
            }
        }
        c.queue.present(surface);
        Ok(Some(gpu))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

    fn read(c: &Composer) -> Vec<u32> {
        let t = &c.target.as_ref().unwrap().texture;
        let stride = (t.width() * 4).next_multiple_of(256);
        let buffer = c.device.create_buffer(&BufferDescriptor {
            label: None,
            size: (stride * t.height()) as u64,
            usage: BufferUsages::MAP_READ | BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let mut encoder = c.device.create_command_encoder(&Default::default());
        encoder.copy_texture_to_buffer(
            t.as_image_copy(),
            TexelCopyBufferInfo {
                buffer: &buffer,
                layout: TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(stride),
                    rows_per_image: None,
                },
            },
            t.size(),
        );
        c.queue.submit([encoder.finish()]);
        buffer
            .slice(..)
            .map_async(MapMode::Read, |result| result.unwrap());
        c.device.poll(PollType::wait_indefinitely()).unwrap();
        let data = buffer.slice(..).get_mapped_range().unwrap();
        data.chunks_exact(stride as usize)
            .flat_map(|row| row[..t.width() as usize * 4].as_chunks::<4>().0)
            .map(|x| u32::from_le_bytes(*x))
            .collect()
    }

    #[test]
    #[ignore = "requires a Metal or Vulkan device"]
    fn compare_composition() {
        let adapter = adapter(&Instance::default(), None).unwrap();
        println!("Backend {:?}", adapter.get_info().backend);
        let mut c = Composer::new(&adapter, FORMAT).unwrap();
        let mut data = vec![0; crate::native::VIDEO_SIZE];
        let mut seed = 374u32;
        for b in &mut data[0x100000..0x181000] {
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            *b = (seed >> 24) as u8;
        }
        for (i, v) in [
            4u16, 0, 0, 0x801f, 0, 0, 23, 10, 132, 10, 132, 81, 23, 81, 0, 0, 0x8000,
        ]
        .into_iter()
        .enumerate()
        {
            data[2 * i..2 * i + 2].copy_from_slice(&v.to_be_bytes());
        }
        let mut reference = vec![0; crate::native::PIXELS];
        let mut count = 0;
        for i in 0..48usize {
            let mut reg = |o: usize, v: u16| {
                data[0x181000 + o..0x181002 + o].copy_from_slice(&v.to_be_bytes())
            };
            for (addr, value) in [
                (0x30, 0xc002),
                (0x32, 0x8021),
                (0x74, 0xde00),
                (0x72, 0xc000),
                (0x9e, 0x800),
                (0xa2, 0xb00),
                (0xa6, 0x3200),
                (0xa8, 0x8000),
                (0xaa, 0x3f00),
                (0x108, 0x090f),
                (0x10e, 0x0514),
                (0xf0, 0x0707),
                (0xf8, 0x0305),
                (0x2a, 0x1200),
                (0xfc, 1),
            ] {
                reg(addr, value);
            }
            reg(0, [0x8000, 0x8011, 0x81e3, 0x8002][i % 4]);
            reg(0x20, if i % 5 == 0 { 0x13 } else { 3 });
            reg(
                0x28,
                [0x1132, 0x1011, 0x1202, 0x2222, 0x1032, 0x0010][i % 6],
            );
            reg(0x22, [0, 0, 0x3401, 0xab02, 0x9903][i % 5]);
            reg(0x9a, ((((i * 13) & 63) << 8) | ((i * 7) & 63)) as u16);
            reg(0xe0, if i % 3 == 0 { 0x12 } else { 0x20 });
            reg(0xd0, if i % 3 == 0 { 0x3020 } else { 0 });
            reg(0xec, [0, 3, 0x203, 0x103, 0x43][i % 5]);
            reg(0xe8, (i % 4) as u16);
            reg(0x200, u16::from(i % 3 == 1));
            let page = i % 32;
            let start = 0x100000 + page * 16384;
            data[start..start + 16384].fill((i * 5) as u8);
            if i & 1 != 0 {
                data[6..8].copy_from_slice(&(0x801f + i as u16).to_be_bytes());
            }
            // These independent fixtures each start with fresh software history.
            let wh = std::thread::scope(|s| {
                s.spawn(|| video::draw_native(&data, &mut reference))
                    .join()
                    .unwrap()
            });
            let mut encoder = c.device.create_command_encoder(&Default::default());
            count += usize::from(c.encode(&mut encoder, &data, 1 << page));
            c.queue.submit([encoder.finish()]);
            let got = read(&c);
            assert_eq!(got.len(), ((wh >> 16) * (wh & 65535)) as usize);
            if let Some(j) = got.iter().zip(&reference).position(|(a, b)| a != b) {
                panic!("scene {i} dot {j}: {:08x} != {:08x}", got[j], reference[j]);
            }
        }
        assert_eq!(count, 48);
        for mode in [0x8000u16, 0x81c3] {
            data[0x181000..0x181002].copy_from_slice(&mode.to_be_bytes());
            for gpu in [false, true] {
                let render = |c: &mut Composer, pixels: &mut [u32]| {
                    if gpu {
                        let mut encoder = c.device.create_command_encoder(&Default::default());
                        assert!(c.encode(&mut encoder, &data, 1));
                        c.queue.submit([encoder.finish()]);
                    } else {
                        video::draw_native(&data, pixels);
                    }
                };
                for _ in 0..8 {
                    render(&mut c, &mut reference)
                }
                c.device.poll(PollType::wait_indefinitely()).unwrap();
                let t = Instant::now();
                for _ in 0..120 {
                    render(&mut c, &mut reference)
                }
                c.device.poll(PollType::wait_indefinitely()).unwrap();
                println!(
                    "mode={mode:x} gpu={gpu} composition {:.3} ms",
                    t.elapsed().as_secs_f64() * 1000. / 120.
                );
            }
        }
    }
}

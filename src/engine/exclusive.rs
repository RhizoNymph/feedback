//! WASAPI exclusive-mode output (Windows): a few milliseconds of latency instead of shared
//! mode's ~40-50 ms, at the cost of locking every other app out of the device (ADR-27).
//! Runs the same `Rt` as the shared-mode cpal stream, on its own event-driven thread.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use anyhow::{Result, anyhow};

use super::Rt;

pub struct Exclusive {
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Drop for Exclusive {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

/// What the device was opened with.
pub struct Opened {
    pub sample_rate: u32,
    pub name: String,
    pub latency: Duration,
}

/// Opens `device` (or the default output) exclusively. `make_rt` builds the audio state
/// once the sample rate is known.
pub fn start(device: Option<String>, make_rt: impl FnOnce(f32) -> Rt + Send + 'static) -> Result<(Exclusive, Opened)> {
    let stop = Arc::new(AtomicBool::new(false));
    let (ready_tx, ready_rx) = std::sync::mpsc::channel::<Result<Opened, String>>();
    let stop_flag = stop.clone();
    let thread = std::thread::Builder::new()
        .name("audio-exclusive".into())
        .spawn(move || {
            if let Err(e) = run(device, make_rt, &stop_flag, &ready_tx) {
                let _ = ready_tx.send(Err(e.to_string()));
            }
        })?;
    let opened = ready_rx
        .recv_timeout(Duration::from_secs(5))
        .map_err(|_| anyhow!("exclusive audio didn't start"))?
        .map_err(|e| anyhow!(e))?;
    Ok((Exclusive { stop, thread: Some(thread) }, opened))
}

fn run(
    device: Option<String>,
    make_rt: impl FnOnce(f32) -> Rt,
    stop: &AtomicBool,
    ready: &std::sync::mpsc::Sender<Result<Opened, String>>,
) -> Result<(), Box<dyn std::error::Error>> {
    use wasapi::*;
    let _ = initialize_mta();
    let dev = match &device {
        Some(name) => DeviceCollection::new(&Direction::Render)?.get_device_with_name(name)?,
        None => get_default_device(&Direction::Render)?,
    };
    let name = dev.get_friendlyname()?;
    let mut client = dev.get_iaudioclient()?;
    let mix_rate = client.get_mixformat().map(|f| f.get_samplespersec()).unwrap_or(48_000);
    // Integer formats, most precise first, at the shared-mode rate first.
    let mut format = None;
    'search: for rate in [mix_rate, 48_000, 44_100] {
        for (bits, valid) in [(24, 24), (32, 24), (32, 32), (16, 16)] {
            let want = WaveFormat::new(bits, valid, &SampleType::Int, rate as usize, 2, None);
            if let Ok(f) = client.is_supported_exclusive_with_quirks(&want) {
                format = Some(f);
                break 'search;
            }
        }
    }
    let format = format.ok_or("the device supports no exclusive-mode format we can write")?;
    let (_, min_period) = client.get_device_period()?;
    let period = client.calculate_aligned_period_near(2 * min_period, Some(128), &format)?;
    let mode = StreamMode::EventsExclusive { period_hns: period };
    if client.initialize_client(&format, &Direction::Render, &mode).is_err() {
        // Retry once with the device's preferred aligned buffer size.
        let frames = client.get_buffer_size()?;
        let aligned = calculate_period_100ns(frames as i64, format.get_samplespersec() as i64);
        client = dev.get_iaudioclient()?;
        client.initialize_client(&format, &Direction::Render, &StreamMode::EventsExclusive { period_hns: aligned })?;
    }
    let event = client.set_get_eventhandle()?;
    let render = client.get_audiorenderclient()?;
    let rate = format.get_samplespersec();
    let block_align = format.get_blockalign() as usize;
    let bytes_per_sample = block_align / 2;
    let container_bits = format.get_bitspersample();
    let buffer_frames = client.get_buffer_size()? as usize;
    let period_time = Duration::from_nanos(period as u64 * 100);

    let mut rt = make_rt(rate as f32);
    let mut floats = vec![0f32; buffer_frames * 2];
    let mut bytes = vec![0u8; buffer_frames * block_align];
    client.start_stream()?;
    let _ = ready.send(Ok(Opened { sample_rate: rate, name, latency: period_time * 2 }));

    while !stop.load(Ordering::Relaxed) {
        let frames = (client.get_available_space_in_frames()? as usize).min(buffer_frames);
        if frames > 0 {
            let out = &mut floats[..frames * 2];
            // A block written now is heard after the one already queued.
            rt.render(out, 2, Instant::now() + period_time);
            let dst = &mut bytes[..frames * block_align];
            for (s, chunk) in out.iter().zip(dst.chunks_exact_mut(bytes_per_sample)) {
                let s = s.clamp(-1.0, 1.0);
                match (container_bits, bytes_per_sample) {
                    (16, 2) => chunk.copy_from_slice(&((s * 32_767.0) as i16).to_le_bytes()),
                    (24, 3) => chunk.copy_from_slice(&((s * 8_388_607.0) as i32).to_le_bytes()[..3]),
                    // 24 valid bits in a 32-bit container, or full 32-bit.
                    _ => chunk.copy_from_slice(&((s as f64 * 2_147_483_647.0) as i32).to_le_bytes()),
                }
            }
            render.write_to_device(frames, dst, None)?;
        }
        if event.wait_for_event(1000).is_err() {
            break;
        }
    }
    let _ = client.stop_stream();
    Ok(())
}

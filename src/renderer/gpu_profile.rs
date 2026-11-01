//! Opt-in GPU timing per node pass (`FEEDBACK_GPU_PROFILE=1`): timestamp queries around each
//! node's render pass, summed and printed every 120 frames. Off by default; when on, the
//! renderer waits for the timings each frame, which costs some throughput.

use std::cell::RefCell;
use std::collections::HashMap;

use crate::graph::NodeId;

const MAX_PASSES: u32 = 256;
/// Pseudo node ids for the downsampling passes.
pub(super) const PREVIEW_BLITS: NodeId = u64::MAX;
pub(super) const VIEW_BLITS: NodeId = u64::MAX - 1;

pub(super) struct GpuProfiler {
    set: wgpu::QuerySet,
    resolve: wgpu::Buffer,
    read: wgpu::Buffer,
    period_ns: f32,
    /// Node of each pass this frame, in timestamp order.
    passes: RefCell<Vec<NodeId>>,
    totals: HashMap<NodeId, f64>,
    frames: u32,
}

impl GpuProfiler {
    pub fn wanted() -> bool {
        std::env::var_os("FEEDBACK_GPU_PROFILE").is_some()
    }

    pub fn new(device: &wgpu::Device, queue: &wgpu::Queue) -> Self {
        let size = MAX_PASSES as u64 * 2 * 8;
        Self {
            set: device.create_query_set(&wgpu::QuerySetDescriptor {
                label: Some("gpu-profile"),
                ty: wgpu::QueryType::Timestamp,
                count: MAX_PASSES * 2,
            }),
            resolve: device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("gpu-profile-resolve"),
                size,
                usage: wgpu::BufferUsages::QUERY_RESOLVE | wgpu::BufferUsages::COPY_SRC,
                mapped_at_creation: false,
            }),
            read: device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("gpu-profile-read"),
                size,
                usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            }),
            period_ns: queue.get_timestamp_period(),
            passes: RefCell::new(Vec::new()),
            totals: HashMap::new(),
            frames: 0,
        }
    }

    /// Timestamp writes for the next pass, attributed to `id` (None once the set is full).
    pub fn pass(&self, id: NodeId) -> Option<wgpu::RenderPassTimestampWrites<'_>> {
        let mut passes = self.passes.borrow_mut();
        let i = passes.len() as u32;
        if i >= MAX_PASSES {
            return None;
        }
        passes.push(id);
        Some(wgpu::RenderPassTimestampWrites {
            query_set: &self.set,
            beginning_of_pass_write_index: Some(2 * i),
            end_of_pass_write_index: Some(2 * i + 1),
        })
    }

    /// Queues the copy-out of this frame's timestamps; call before `finish`.
    pub fn resolve(&self, encoder: &mut wgpu::CommandEncoder) {
        let n = self.passes.borrow().len() as u32;
        if n == 0 {
            return;
        }
        encoder.resolve_query_set(&self.set, 0..2 * n, &self.resolve, 0);
        encoder.copy_buffer_to_buffer(&self.resolve, 0, &self.read, 0, n as u64 * 16);
    }

    /// Waits for this frame's timings after submit, accumulates them and prints a summary.
    pub fn collect(&mut self, device: &wgpu::Device) {
        let passes = std::mem::take(&mut *self.passes.borrow_mut());
        if passes.is_empty() {
            return;
        }
        let slice = self.read.slice(..passes.len() as u64 * 16);
        slice.map_async(wgpu::MapMode::Read, |_| {});
        let _ = device.poll(wgpu::PollType::Wait { submission_index: None, timeout: None });
        {
            let Ok(data) = slice.get_mapped_range() else {
                self.read.unmap();
                return;
            };
            let stamps: &[u64] = bytemuck::cast_slice(&data);
            for (i, id) in passes.iter().enumerate() {
                let ticks = stamps[2 * i + 1].saturating_sub(stamps[2 * i]);
                *self.totals.entry(*id).or_default() += ticks as f64 * self.period_ns as f64 / 1e6;
            }
        }
        self.read.unmap();
        self.frames += 1;
        if self.frames == 120 {
            let mut v: Vec<(NodeId, f64)> =
                self.totals.drain().map(|(id, ms)| (id, ms / self.frames as f64)).collect();
            v.sort_by(|a, b| b.1.total_cmp(&a.1));
            let total: f64 = v.iter().map(|x| x.1).sum();
            let label = |id: NodeId| match id {
                PREVIEW_BLITS => "previews".to_string(),
                VIEW_BLITS => "views".to_string(),
                id => format!("#{id}"),
            };
            let top: Vec<String> = v.iter().take(8).map(|(id, ms)| format!("{} {ms:.2}", label(*id))).collect();
            eprintln!("gpu: node passes {total:.2} ms/frame over {} nodes; top: {}", v.len(), top.join(", "));
            self.frames = 0;
        }
    }
}

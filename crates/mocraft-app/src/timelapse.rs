//! Bounded timelapse frame capture, deterministic APNG assembly, and cancellable export.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};

use png::{BitDepth, BlendOp, ColorType, DisposeOp, Encoder};
use serde::Serialize;
use tauri::{State, command};

use crate::engine::{EngineState, Frame, MAX_DIMENSION, validate_dimension};

pub const DEFAULT_MAX_FRAMES: usize = 240;
pub const DEFAULT_MAX_FRAME_PIXELS: usize = MAX_DIMENSION as usize * MAX_DIMENSION as usize;

/// Managed timelapse recorder and active background export.
#[derive(Default)]
pub struct TimelapseState(pub Mutex<TimelapseManager>);

#[derive(Default)]
pub struct TimelapseManager {
    recorder: TimelapseRecorder,
    export: Option<TimelapseExport>,
}

impl TimelapseManager {
    fn record(&mut self, frame: &Frame) -> Result<usize, String> {
        self.recorder.record(frame)
    }

    fn start_export(&mut self, delay_ms: u32, loops: u32) -> Result<ExportStatus, String> {
        if self
            .export
            .as_ref()
            .is_some_and(|export| export.status().phase == ExportPhase::Running)
        {
            return Err("timelapse export is already running".to_owned());
        }
        // Validate delay before draining recorded frames so invalid settings preserve captures.
        delay_fraction(delay_ms)?;
        if self.recorder.is_empty() {
            return Err("timelapse has no recorded frames".to_owned());
        }
        let frames = self.recorder.take_frames();
        let export = TimelapseExport::start(frames, delay_ms, loops);
        let status = export.status();
        self.export = Some(export);
        Ok(status)
    }

    fn export_status(&self) -> ExportStatus {
        self.export
            .as_ref()
            .map_or_else(ExportStatus::idle, TimelapseExport::status)
    }

    fn cancel_export(&self) -> ExportStatus {
        match self.export.as_ref() {
            Some(export) => {
                export.cancel();
                export.status()
            }
            None => ExportStatus::idle(),
        }
    }
}

/// Captured straight-alpha RGBA8 frame owned by the timelapse store.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RecordedFrame {
    pub width: u32,
    pub height: u32,
    pub pixels: Vec<u8>,
}

/// Bounded in-memory frame buffer for timelapse capture.
///
/// Recording returns an error when full without evicting existing frames.
/// Calling `cancel` or `take_frames` clears the stored frames.
#[derive(Debug)]
pub struct TimelapseRecorder {
    max_frames: usize,
    max_frame_pixels: usize,
    frames: Vec<RecordedFrame>,
}

impl Default for TimelapseRecorder {
    fn default() -> Self {
        Self::new(DEFAULT_MAX_FRAMES, DEFAULT_MAX_FRAME_PIXELS)
    }
}

impl TimelapseRecorder {
    pub fn new(max_frames: usize, max_frame_pixels: usize) -> Self {
        Self {
            max_frames,
            max_frame_pixels,
            frames: Vec::new(),
        }
    }

    #[cfg(test)]
    pub fn len(&self) -> usize {
        self.frames.len()
    }

    pub fn is_empty(&self) -> bool {
        self.frames.is_empty()
    }

    /// Copy a composited frame into the bounded buffer; returns the new frame count.
    ///
    /// Returns an error if the buffer is full, dimensions or byte length are invalid,
    /// or dimensions do not match the first recorded frame.
    pub fn record(&mut self, frame: &Frame) -> Result<usize, String> {
        validate_frame_bytes(
            frame.width,
            frame.height,
            frame.pixels.len(),
            self.max_frame_pixels,
        )?;
        if self.frames.len() >= self.max_frames {
            return Err(format!(
                "timelapse buffer is full (limit {} frames)",
                self.max_frames
            ));
        }
        if let Some(first) = self.frames.first()
            && (first.width != frame.width || first.height != frame.height)
        {
            return Err("timelapse frame dimensions must match existing frames".to_owned());
        }
        self.frames.push(RecordedFrame {
            width: frame.width,
            height: frame.height,
            pixels: frame.pixels.clone(),
        });
        Ok(self.frames.len())
    }

    /// Drain and return all captured frames, clearing the store.
    pub fn take_frames(&mut self) -> Vec<RecordedFrame> {
        std::mem::take(&mut self.frames)
    }

    /// Discard all captured frames and release buffer capacity.
    #[cfg(test)]
    pub fn cancel(&mut self) {
        self.frames.clear();
        self.frames.shrink_to_fit();
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum ExportPhase {
    Idle,
    Running,
    Complete,
    Cancelled,
    Failed,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ExportStatus {
    pub phase: ExportPhase,
    pub completed_frames: usize,
    pub total_frames: usize,
    pub error: Option<String>,
    pub bytes: Option<Vec<u8>>,
}

impl ExportStatus {
    fn idle() -> Self {
        Self {
            phase: ExportPhase::Idle,
            completed_frames: 0,
            total_frames: 0,
            error: None,
            bytes: None,
        }
    }
}

/// Background APNG assembly job with cooperative cancellation and progress polling.
pub struct TimelapseExport {
    cancel_flag: Arc<AtomicBool>,
    shared: Arc<Mutex<ExportStatus>>,
    worker: Option<JoinHandle<()>>,
}

impl TimelapseExport {
    pub fn start(frames: Vec<RecordedFrame>, delay_ms: u32, loops: u32) -> Self {
        let total_frames = frames.len();
        let cancel_flag = Arc::new(AtomicBool::new(false));
        let shared = Arc::new(Mutex::new(ExportStatus {
            phase: ExportPhase::Running,
            completed_frames: 0,
            total_frames,
            error: None,
            bytes: None,
        }));
        let worker_cancel = Arc::clone(&cancel_flag);
        let worker_shared = Arc::clone(&shared);
        let spawned = thread::Builder::new()
            .name("mocraft-timelapse-export".to_owned())
            .spawn(move || {
                let progress_shared = Arc::clone(&worker_shared);
                let result = assemble_apng_with_progress(
                    &frames,
                    delay_ms,
                    loops,
                    Some(&worker_cancel),
                    |done| {
                        if let Ok(mut status) = progress_shared.lock()
                            && status.phase == ExportPhase::Running
                        {
                            status.completed_frames = done;
                        }
                    },
                );
                match result {
                    Ok(Some(bytes)) => {
                        if let Ok(mut status) = worker_shared.lock()
                            && !worker_cancel.load(Ordering::Acquire)
                            && status.phase == ExportPhase::Running
                        {
                            status.phase = ExportPhase::Complete;
                            status.completed_frames = total_frames;
                            status.bytes = Some(bytes);
                            status.error = None;
                        }
                    }
                    Ok(None) => {
                        if let Ok(mut status) = worker_shared.lock()
                            && status.phase != ExportPhase::Failed
                        {
                            status.phase = ExportPhase::Cancelled;
                            status.bytes = None;
                            status.error = None;
                        }
                    }
                    Err(error) => {
                        if let Ok(mut status) = worker_shared.lock() {
                            if worker_cancel.load(Ordering::Acquire)
                                || status.phase == ExportPhase::Cancelled
                            {
                                status.phase = ExportPhase::Cancelled;
                                status.bytes = None;
                                status.error = None;
                            } else {
                                status.phase = ExportPhase::Failed;
                                status.bytes = None;
                                status.error = Some(error);
                            }
                        }
                    }
                }
            });
        let worker = match spawned {
            Ok(handle) => Some(handle),
            Err(error) => {
                if let Ok(mut status) = shared.lock() {
                    status.phase = ExportPhase::Failed;
                    status.error =
                        Some(format!("failed to start timelapse export thread: {error}"));
                }
                None
            }
        };
        Self {
            cancel_flag,
            shared,
            worker,
        }
    }

    pub fn status(&self) -> ExportStatus {
        self.shared
            .lock()
            .map(|status| status.clone())
            .unwrap_or_else(|_| ExportStatus {
                phase: ExportPhase::Failed,
                completed_frames: 0,
                total_frames: 0,
                error: Some("timelapse export status unavailable".to_owned()),
                bytes: None,
            })
    }

    /// Request cancellation and drop any published output bytes.
    pub fn cancel(&self) {
        self.cancel_flag.store(true, Ordering::Release);
        if let Ok(mut status) = self.shared.lock()
            && matches!(status.phase, ExportPhase::Running | ExportPhase::Complete)
        {
            status.phase = ExportPhase::Cancelled;
            status.bytes = None;
            status.error = None;
        }
    }

    #[cfg(test)]
    pub fn wait(&mut self) -> ExportStatus {
        if let Some(handle) = self.worker.take() {
            let _ = handle.join();
        }
        self.status()
    }
}

impl Drop for TimelapseExport {
    fn drop(&mut self) {
        self.cancel_flag.store(true, Ordering::Release);
        if let Some(handle) = self.worker.take() {
            let _ = handle.join();
        }
    }
}

fn validate_frame_bytes(
    width: u32,
    height: u32,
    pixels_len: usize,
    max_frame_pixels: usize,
) -> Result<usize, String> {
    if width == 0 || height == 0 {
        return Err("timelapse frame dimensions must be positive".to_owned());
    }
    validate_dimension(width)?;
    validate_dimension(height)?;
    let pixels = u64::from(width)
        .checked_mul(u64::from(height))
        .ok_or_else(|| "timelapse frame dimensions overflow".to_owned())?;
    if pixels > max_frame_pixels as u64 {
        return Err(format!(
            "timelapse frame exceeds pixel budget ({max_frame_pixels})"
        ));
    }
    let expected_bytes = usize::try_from(pixels)
        .ok()
        .and_then(|count| count.checked_mul(4))
        .ok_or_else(|| "timelapse frame byte size overflow".to_owned())?;
    if pixels_len != expected_bytes {
        return Err("timelapse frame byte length does not match dimensions".to_owned());
    }
    Ok(expected_bytes)
}

fn gcd(mut a: u32, mut b: u32) -> u32 {
    while b != 0 {
        let remainder = a % b;
        a = b;
        b = remainder;
    }
    a
}

fn delay_fraction(delay_ms: u32) -> Result<(u16, u16), String> {
    if delay_ms == 0 {
        return Err("frame delay must be greater than zero".to_owned());
    }
    let divisor = gcd(delay_ms, 1000);
    let num = u16::try_from(delay_ms / divisor)
        .map_err(|_| format!("frame delay {delay_ms} ms exceeds APNG limit"))?;
    let den = u16::try_from(1000 / divisor)
        .map_err(|_| format!("frame delay {delay_ms} ms exceeds APNG limit"))?;
    Ok((num, den))
}

fn is_cancelled(cancel: Option<&AtomicBool>) -> bool {
    cancel.is_some_and(|flag| flag.load(Ordering::Acquire))
}

/// Assemble straight-alpha RGBA8 frames into a deterministic APNG.
#[cfg(test)]
pub fn assemble_apng(
    frames: &[RecordedFrame],
    delay_ms: u32,
    loops: u32,
) -> Result<Vec<u8>, String> {
    match assemble_apng_with_progress(frames, delay_ms, loops, None, |_| {})? {
        Some(bytes) => Ok(bytes),
        None => Err("timelapse export cancelled".to_owned()),
    }
}

fn assemble_apng_with_progress(
    frames: &[RecordedFrame],
    delay_ms: u32,
    loops: u32,
    cancel: Option<&AtomicBool>,
    mut on_progress: impl FnMut(usize),
) -> Result<Option<Vec<u8>>, String> {
    if frames.is_empty() {
        return Err("timelapse has no frames to export".to_owned());
    }
    let num_frames =
        u32::try_from(frames.len()).map_err(|_| "too many frames for APNG".to_owned())?;
    let (delay_num, delay_den) = delay_fraction(delay_ms)?;
    let width = frames[0].width;
    let height = frames[0].height;
    let expected_bytes = validate_frame_bytes(
        width,
        height,
        frames[0].pixels.len(),
        DEFAULT_MAX_FRAME_PIXELS,
    )?;
    for (index, frame) in frames.iter().enumerate().skip(1) {
        if frame.width != width || frame.height != height {
            return Err(format!(
                "timelapse frame {index} dimensions {}x{} do not match {}x{}",
                frame.width, frame.height, width, height
            ));
        }
        if frame.pixels.len() != expected_bytes {
            return Err(format!(
                "timelapse frame {index} byte length does not match dimensions"
            ));
        }
    }
    if is_cancelled(cancel) {
        return Ok(None);
    }

    let mut bytes = Vec::new();
    {
        let mut encoder = Encoder::new(&mut bytes, width, height);
        encoder.set_color(ColorType::Rgba);
        encoder.set_depth(BitDepth::Eight);
        encoder
            .set_animated(num_frames, loops)
            .map_err(|error| format!("failed to configure APNG animation: {error}"))?;
        encoder
            .set_sep_def_img(false)
            .map_err(|error| format!("failed to configure APNG default image: {error}"))?;
        encoder
            .set_frame_delay(delay_num, delay_den)
            .map_err(|error| format!("failed to configure APNG frame delay: {error}"))?;
        encoder
            .set_blend_op(BlendOp::Source)
            .map_err(|error| format!("failed to configure APNG blend op: {error}"))?;
        encoder
            .set_dispose_op(DisposeOp::None)
            .map_err(|error| format!("failed to configure APNG dispose op: {error}"))?;
        encoder.validate_sequence(true);
        let mut writer = encoder
            .write_header()
            .map_err(|error| format!("failed to write APNG header: {error}"))?;
        for (index, frame) in frames.iter().enumerate() {
            if is_cancelled(cancel) {
                return Ok(None);
            }
            writer
                .write_image_data(&frame.pixels)
                .map_err(|error| format!("failed to write APNG frame {index}: {error}"))?;
            on_progress(index + 1);
        }
        if is_cancelled(cancel) {
            return Ok(None);
        }
        writer
            .finish()
            .map_err(|error| format!("failed to finalize APNG: {error}"))?;
    }
    if is_cancelled(cancel) {
        return Ok(None);
    }
    Ok(Some(bytes))
}

/// Capture the current composited frame into the bounded timelapse store.
#[command]
pub fn timelapse_record(
    engine: State<'_, EngineState>,
    state: State<'_, TimelapseState>,
) -> Result<usize, String> {
    let frame = engine.0.lock().map_err(|error| error.to_string())?.frame();
    state
        .0
        .lock()
        .map_err(|error| error.to_string())?
        .record(&frame)
}

/// Drain recorded frames and start assembling an APNG on a background thread.
#[command]
pub fn timelapse_export_start(
    state: State<'_, TimelapseState>,
    delay_ms: u32,
    loops: Option<u32>,
) -> Result<ExportStatus, String> {
    state
        .0
        .lock()
        .map_err(|error| error.to_string())?
        .start_export(delay_ms, loops.unwrap_or(0))
}

/// Poll the active or most recent timelapse export status and output bytes.
#[command]
pub fn timelapse_export_status(state: State<'_, TimelapseState>) -> Result<ExportStatus, String> {
    Ok(state
        .0
        .lock()
        .map_err(|error| error.to_string())?
        .export_status())
}

/// Cancel the active timelapse export and clear any published output bytes.
#[command]
pub fn timelapse_export_cancel(state: State<'_, TimelapseState>) -> Result<ExportStatus, String> {
    Ok(state
        .0
        .lock()
        .map_err(|error| error.to_string())?
        .cancel_export())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::{GraphicsBackend, GraphicsInfo, GraphicsMode};

    fn make_frame(width: u32, height: u32, color: [u8; 4]) -> Frame {
        let count = width as usize * height as usize;
        let mut pixels = Vec::with_capacity(count * 4);
        for _ in 0..count {
            pixels.extend_from_slice(&color);
        }
        Frame {
            width,
            height,
            pixels,
            graphics: GraphicsInfo {
                mode: GraphicsMode::Software,
                backend: GraphicsBackend::Software,
                reason: None,
            },
        }
    }

    fn make_recorded(width: u32, height: u32, color: [u8; 4]) -> RecordedFrame {
        let frame = make_frame(width, height, color);
        RecordedFrame {
            width: frame.width,
            height: frame.height,
            pixels: frame.pixels,
        }
    }

    type PngChunk<'a> = ([u8; 4], &'a [u8]);

    fn parse_png_chunks(bytes: &[u8]) -> Result<Vec<PngChunk<'_>>, &'static str> {
        const SIGNATURE: [u8; 8] = [137, 80, 78, 71, 13, 10, 26, 10];
        if bytes.len() < SIGNATURE.len() || bytes[..8] != SIGNATURE {
            return Err("missing PNG signature");
        }
        let mut offset = SIGNATURE.len();
        let mut chunks = Vec::new();
        while offset < bytes.len() {
            let len_bytes: [u8; 4] = bytes
                .get(offset..offset + 4)
                .and_then(|slice| slice.try_into().ok())
                .ok_or("truncated chunk length")?;
            let length = u32::from_be_bytes(len_bytes) as usize;
            offset += 4;
            let kind: [u8; 4] = bytes
                .get(offset..offset + 4)
                .and_then(|slice| slice.try_into().ok())
                .ok_or("truncated chunk type")?;
            offset += 4;
            let end = offset.checked_add(length).ok_or("chunk length overflow")?;
            let data = bytes.get(offset..end).ok_or("truncated chunk data")?;
            offset = end;
            if bytes.get(offset..offset + 4).is_none() {
                return Err("truncated chunk crc");
            }
            offset += 4;
            chunks.push((kind, data));
        }
        Ok(chunks)
    }

    #[test]
    fn recorder_enforces_limits_copies_frames_and_clears_on_cancel_or_take() {
        let mut recorder = TimelapseRecorder::new(2, 4);
        assert!(recorder.is_empty());

        let mut first = make_frame(2, 2, [10, 20, 30, 255]);
        assert_eq!(recorder.record(&first), Ok(1));
        first.pixels[0] = 250;

        let second = make_frame(2, 2, [40, 50, 60, 128]);
        assert_eq!(recorder.record(&second), Ok(2));
        assert!(recorder.record(&second).is_err());
        assert_eq!(recorder.len(), 2);

        let taken = recorder.take_frames();
        assert!(recorder.is_empty());
        assert_eq!(taken.len(), 2);
        assert_eq!(taken[0].pixels[0], 10);

        assert!(recorder.record(&make_frame(3, 2, [0, 0, 0, 255])).is_err());
        assert!(recorder.record(&make_frame(0, 2, [0, 0, 0, 255])).is_err());

        let mut bad = make_frame(2, 2, [0, 0, 0, 255]);
        bad.pixels.pop();
        assert!(recorder.record(&bad).is_err());

        assert_eq!(recorder.record(&make_frame(2, 2, [1, 2, 3, 255])), Ok(1));
        assert!(recorder.record(&make_frame(1, 2, [1, 2, 3, 255])).is_err());

        recorder.cancel();
        assert!(recorder.is_empty());
        assert_eq!(recorder.len(), 0);
    }

    #[test]
    fn assemble_apng_is_deterministic_and_structurally_valid() {
        let frames = vec![
            make_recorded(2, 2, [255, 0, 0, 255]),
            make_recorded(2, 2, [0, 255, 0, 180]),
            make_recorded(2, 2, [0, 0, 255, 255]),
        ];

        let first = assemble_apng(&frames, 100, 0).expect("first encode");
        let second = assemble_apng(&frames, 100, 0).expect("second encode");
        assert_eq!(first, second);

        let chunks = parse_png_chunks(&first).expect("valid PNG chunks");
        assert_eq!(chunks.first().map(|(kind, _)| *kind), Some(*b"IHDR"));
        assert_eq!(chunks.last().map(|(kind, _)| *kind), Some(*b"IEND"));

        let actl = chunks
            .iter()
            .find(|(kind, _)| kind == b"acTL")
            .map(|(_, data)| *data)
            .expect("acTL chunk present");
        assert_eq!(actl.len(), 8);
        assert_eq!(u32::from_be_bytes(actl[0..4].try_into().unwrap()), 3);
        assert_eq!(u32::from_be_bytes(actl[4..8].try_into().unwrap()), 0);

        let fctls: Vec<&[u8]> = chunks
            .iter()
            .filter(|(kind, _)| kind == b"fcTL")
            .map(|(_, data)| *data)
            .collect();
        assert_eq!(fctls.len(), 3);
        assert_eq!(u16::from_be_bytes(fctls[0][20..22].try_into().unwrap()), 1);
        assert_eq!(u16::from_be_bytes(fctls[0][22..24].try_into().unwrap()), 10);

        let idat_count = chunks.iter().filter(|(kind, _)| kind == b"IDAT").count();
        let fdat_count = chunks.iter().filter(|(kind, _)| kind == b"fdAT").count();
        assert_eq!(idat_count, 1);
        assert_eq!(fdat_count, 2);

        let looped = assemble_apng(&frames, 250, 5).expect("looped encode");
        let looped_chunks = parse_png_chunks(&looped).expect("valid looped chunks");
        let looped_actl = looped_chunks
            .iter()
            .find(|(kind, _)| kind == b"acTL")
            .map(|(_, data)| *data)
            .expect("looped acTL");
        assert_eq!(u32::from_be_bytes(looped_actl[4..8].try_into().unwrap()), 5);
    }

    #[test]
    fn assemble_apng_rejects_invalid_inputs() {
        let valid = make_recorded(2, 2, [10, 20, 30, 255]);
        assert!(assemble_apng(&[], 100, 0).is_err());
        assert!(assemble_apng(std::slice::from_ref(&valid), 0, 0).is_err());
        assert!(assemble_apng(std::slice::from_ref(&valid), 65_537, 0).is_err());

        let mismatched = vec![valid.clone(), make_recorded(3, 2, [10, 20, 30, 255])];
        assert!(assemble_apng(&mismatched, 100, 0).is_err());

        let zero_dim = vec![RecordedFrame {
            width: 0,
            height: 2,
            pixels: Vec::new(),
        }];
        assert!(assemble_apng(&zero_dim, 100, 0).is_err());

        let too_wide = vec![RecordedFrame {
            width: MAX_DIMENSION + 1,
            height: 1,
            pixels: vec![0; (MAX_DIMENSION as usize + 1) * 4],
        }];
        assert!(assemble_apng(&too_wide, 100, 0).is_err());

        let truncated = vec![RecordedFrame {
            width: 2,
            height: 2,
            pixels: vec![0; 15],
        }];
        assert!(assemble_apng(&truncated, 100, 0).is_err());
    }

    #[test]
    fn export_completes_and_cancel_leaves_no_bytes() {
        let frames = vec![
            make_recorded(4, 4, [200, 50, 50, 255]),
            make_recorded(4, 4, [50, 200, 50, 255]),
        ];
        let expected = assemble_apng(&frames, 50, 0).expect("reference encode");

        let mut completed = TimelapseExport::start(frames.clone(), 50, 0);
        let done = completed.wait();
        assert_eq!(done.phase, ExportPhase::Complete);
        assert_eq!(done.completed_frames, 2);
        assert_eq!(done.total_frames, 2);
        assert!(done.error.is_none());
        assert_eq!(done.bytes, Some(expected));

        let mut cancelled = TimelapseExport::start(frames, 50, 0);
        cancelled.cancel();
        let after_cancel = cancelled.wait();
        assert_eq!(after_cancel.phase, ExportPhase::Cancelled);
        assert!(after_cancel.bytes.is_none());
        assert!(after_cancel.error.is_none());
    }

    #[test]
    fn manager_preserves_frames_on_invalid_export_and_handles_idle_cancel() {
        let mut manager = TimelapseManager::default();
        assert_eq!(manager.export_status().phase, ExportPhase::Idle);
        let idle_cancel = manager.cancel_export();
        assert_eq!(idle_cancel.phase, ExportPhase::Idle);
        assert!(idle_cancel.bytes.is_none());
        assert!(manager.start_export(100, 0).is_err());

        assert_eq!(manager.record(&make_frame(2, 2, [1, 2, 3, 255])), Ok(1));
        assert!(manager.start_export(0, 0).is_err());
        assert_eq!(manager.recorder.len(), 1);
    }
}

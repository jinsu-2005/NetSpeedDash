use crate::network::winhttp::{
    https_get_bytes, stream_download_chunks_abortable, stream_upload_payload_abortable,
    WinHttpCancelHub,
};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SpeedTestPhase {
    Idle,
    Ping,
    Download,
    Upload,
    Done,
    Error,
}

impl SpeedTestPhase {
    pub fn id(self) -> &'static str {
        match self {
            Self::Idle => "idle",
            Self::Ping => "ping",
            Self::Download => "download",
            Self::Upload => "upload",
            Self::Done => "done",
            Self::Error => "error",
        }
    }
}

#[derive(Debug, Clone)]
pub struct SpeedTestProgress {
    pub phase: SpeedTestPhase,
    pub progress: f32,
    pub live_mbps: f64,
    pub ping_ms: Option<f64>,
    pub jitter_ms: Option<f64>,
    pub download_mbps: Option<f64>,
    pub upload_mbps: Option<f64>,
    pub server_info: String,
    pub error_message: Option<String>,
    pub waveform: Vec<f64>,
}

const UA: &str = concat!("NetSpeedDash/", env!("CARGO_PKG_VERSION"));

pub fn run_speed_test<F>(cancel: Arc<AtomicBool>, mut on_progress: F)
where
    F: FnMut(SpeedTestProgress),
{
    let server_info = "Cloudflare Global Edge (speed.cloudflare.com)".to_string();
    let mut ping_avg = None;
    let mut jitter_val = None;
    let mut waveform: Vec<f64> = Vec::with_capacity(40);

    // Stage 1: Ping & Jitter (10 lightweight probes)
    let mut rtts = Vec::with_capacity(10);
    for i in 0..10 {
        if cancel.load(Ordering::Acquire) {
            on_progress(SpeedTestProgress {
                phase: SpeedTestPhase::Idle,
                progress: 0.0,
                live_mbps: 0.0,
                ping_ms: ping_avg,
                jitter_ms: jitter_val,
                download_mbps: None,
                upload_mbps: None,
                server_info,
                error_message: None,
                waveform,
            });
            return;
        }
        let t0 = Instant::now();
        let res = https_get_bytes("https://speed.cloudflare.com/__down?bytes=0", UA, None, 2500);
        if res.is_ok() {
            let ms = t0.elapsed().as_secs_f64() * 1000.0;
            // Warm up on probe 0 if TLS handshake inflated it excessively (> 3x rest), keep all otherwise
            if i > 0 || rtts.is_empty() {
                rtts.push(ms);
            }
        }
        let cur_avg = if rtts.is_empty() {
            None
        } else {
            let min_or_trimmed = if rtts.len() > 3 { &rtts[1..] } else { &rtts[..] };
            Some(min_or_trimmed.iter().sum::<f64>() / min_or_trimmed.len() as f64)
        };
        let cur_jit = compute_jitter(&rtts);
        ping_avg = cur_avg;
        jitter_val = cur_jit;

        on_progress(SpeedTestProgress {
            phase: SpeedTestPhase::Ping,
            progress: (i as f32 + 1.0) / 10.0 * 0.2,
            live_mbps: 0.0,
            ping_ms: ping_avg,
            jitter_ms: jitter_val,
            download_mbps: None,
            upload_mbps: None,
            server_info: server_info.clone(),
            error_message: None,
            waveform: waveform.clone(),
        });
    }

    if rtts.is_empty() {
        on_progress(SpeedTestProgress {
            phase: SpeedTestPhase::Error,
            progress: 0.0,
            live_mbps: 0.0,
            ping_ms: None,
            jitter_ms: None,
            download_mbps: None,
            upload_mbps: None,
            server_info,
            error_message: Some("Could not reach speed.cloudflare.com".to_string()),
            waveform,
        });
        return;
    }

    // Stage 2: Multi-stream Download (4 parallel workers x 25 MB, 8s cap)
    let dl_bytes = Arc::new(AtomicU64::new(0));
    let dl_stage_cancel = Arc::new(AtomicBool::new(false));
    let dl_hub = WinHttpCancelHub::new();
    let dl_start = Instant::now();
    let dl_cap = Duration::from_secs(8);

    std::thread::scope(|scope| {
        let mut workers = Vec::new();
        for _ in 0..4 {
            let bytes_acc = Arc::clone(&dl_bytes);
            let stage_cancel = Arc::clone(&dl_stage_cancel);
            let user_cancel = Arc::clone(&cancel);
            let hub_ref = &dl_hub;
            workers.push(scope.spawn(move || {
                while !user_cancel.load(Ordering::Acquire) && !stage_cancel.load(Ordering::Acquire) {
                    let res = stream_download_chunks_abortable(
                        "https://speed.cloudflare.com/__down?bytes=25000000",
                        UA,
                        3000,
                        &stage_cancel,
                        Some(hub_ref),
                        |chunk| {
                            if user_cancel.load(Ordering::Acquire)
                                || stage_cancel.load(Ordering::Acquire)
                            {
                                stage_cancel.store(true, Ordering::Release);
                                return Err("stop".to_string());
                            }
                            bytes_acc.fetch_add(chunk.len() as u64, Ordering::Relaxed);
                            Ok(())
                        },
                    );
                    if res.is_err()
                        || user_cancel.load(Ordering::Acquire)
                        || stage_cancel.load(Ordering::Acquire)
                    {
                        break;
                    }
                }
            }));
        }

        let mut prev_bytes = 0u64;
        let mut last_wave = Instant::now();
        loop {
            if cancel.load(Ordering::Acquire) {
                dl_stage_cancel.store(true, Ordering::Release);
                dl_hub.abort_all();
                break;
            }
            let elapsed = dl_start.elapsed();
            let secs = elapsed.as_secs_f64().max(0.05);
            let total_now = dl_bytes.load(Ordering::Relaxed);
            let mbps = (total_now as f64 * 8.0) / (secs * 1_000_000.0);
            let wave_dt = last_wave.elapsed().as_secs_f64();
            if wave_dt >= 0.19 {
                let delta_b = total_now.saturating_sub(prev_bytes);
                let inst_mbps = (delta_b as f64 * 8.0) / (wave_dt * 1_000_000.0);
                if waveform.len() >= 40 {
                    waveform.remove(0);
                }
                waveform.push(inst_mbps.max(0.0));
                prev_bytes = total_now;
                last_wave = Instant::now();
            }
            let stage_frac = (elapsed.as_secs_f32() / dl_cap.as_secs_f32()).clamp(0.0, 1.0);

            on_progress(SpeedTestProgress {
                phase: SpeedTestPhase::Download,
                progress: 0.2 + stage_frac * 0.4,
                live_mbps: mbps,
                ping_ms: ping_avg,
                jitter_ms: jitter_val,
                download_mbps: Some(mbps),
                upload_mbps: None,
                server_info: server_info.clone(),
                error_message: None,
                waveform: waveform.clone(),
            });

            if elapsed >= dl_cap {
                dl_stage_cancel.store(true, Ordering::Release);
                dl_hub.abort_all();
                break;
            }
            std::thread::sleep(Duration::from_millis(80));
        }

        for w in workers {
            let _ = w.join();
        }
    });

    if cancel.load(Ordering::Acquire) {
        on_progress(SpeedTestProgress {
            phase: SpeedTestPhase::Idle,
            progress: 0.0,
            live_mbps: 0.0,
            ping_ms: ping_avg,
            jitter_ms: jitter_val,
            download_mbps: None,
            upload_mbps: None,
            server_info,
            error_message: None,
            waveform,
        });
        return;
    }

    let dl_secs = dl_start.elapsed().as_secs_f64().max(0.1);
    let final_dl_mbps = (dl_bytes.load(Ordering::Relaxed) as f64 * 8.0) / (dl_secs * 1_000_000.0);

    // Stage 3: Multi-stream Upload (4 parallel workers x 4 MB posts, 8s cap)
    let ul_bytes = Arc::new(AtomicU64::new(0));
    let ul_stage_cancel = Arc::new(AtomicBool::new(false));
    let ul_hub = WinHttpCancelHub::new();
    let ul_start = Instant::now();
    let ul_cap = Duration::from_secs(8);
    waveform.clear();

    std::thread::scope(|scope| {
        let mut workers = Vec::new();
        for _ in 0..4 {
            let bytes_acc = Arc::clone(&ul_bytes);
            let stage_cancel = Arc::clone(&ul_stage_cancel);
            let user_cancel = Arc::clone(&cancel);
            let hub_ref = &ul_hub;
            workers.push(scope.spawn(move || {
                while !user_cancel.load(Ordering::Acquire) && !stage_cancel.load(Ordering::Acquire) {
                    let res = stream_upload_payload_abortable(
                        "https://speed.cloudflare.com/__up",
                        UA,
                        4_000_000,
                        3000,
                        &stage_cancel,
                        Some(hub_ref),
                        |written| {
                            if user_cancel.load(Ordering::Acquire) {
                                stage_cancel.store(true, Ordering::Release);
                            }
                            bytes_acc.fetch_add(written, Ordering::Relaxed);
                        },
                    );
                    if res.is_err()
                        || user_cancel.load(Ordering::Acquire)
                        || stage_cancel.load(Ordering::Acquire)
                    {
                        break;
                    }
                }
            }));
        }

        let mut prev_bytes = 0u64;
        let mut last_wave = Instant::now();
        loop {
            if cancel.load(Ordering::Acquire) {
                ul_stage_cancel.store(true, Ordering::Release);
                ul_hub.abort_all();
                break;
            }
            let elapsed = ul_start.elapsed();
            let secs = elapsed.as_secs_f64().max(0.05);
            let total_now = ul_bytes.load(Ordering::Relaxed);
            let mbps = (total_now as f64 * 8.0) / (secs * 1_000_000.0);
            let wave_dt = last_wave.elapsed().as_secs_f64();
            if wave_dt >= 0.19 {
                let delta_b = total_now.saturating_sub(prev_bytes);
                let inst_mbps = (delta_b as f64 * 8.0) / (wave_dt * 1_000_000.0);
                if waveform.len() >= 40 {
                    waveform.remove(0);
                }
                waveform.push(inst_mbps.max(0.0));
                prev_bytes = total_now;
                last_wave = Instant::now();
            }
            let stage_frac = (elapsed.as_secs_f32() / ul_cap.as_secs_f32()).clamp(0.0, 1.0);

            on_progress(SpeedTestProgress {
                phase: SpeedTestPhase::Upload,
                progress: 0.6 + stage_frac * 0.4,
                live_mbps: mbps,
                ping_ms: ping_avg,
                jitter_ms: jitter_val,
                download_mbps: Some(final_dl_mbps),
                upload_mbps: Some(mbps),
                server_info: server_info.clone(),
                error_message: None,
                waveform: waveform.clone(),
            });

            if elapsed >= ul_cap {
                ul_stage_cancel.store(true, Ordering::Release);
                ul_hub.abort_all();
                break;
            }
            std::thread::sleep(Duration::from_millis(80));
        }

        for w in workers {
            let _ = w.join();
        }
    });

    if cancel.load(Ordering::Acquire) {
        on_progress(SpeedTestProgress {
            phase: SpeedTestPhase::Idle,
            progress: 0.0,
            live_mbps: 0.0,
            ping_ms: ping_avg,
            jitter_ms: jitter_val,
            download_mbps: Some(final_dl_mbps),
            upload_mbps: None,
            server_info,
            error_message: None,
            waveform,
        });
        return;
    }

    let ul_secs = ul_start.elapsed().as_secs_f64().max(0.1);
    let final_ul_mbps = (ul_bytes.load(Ordering::Relaxed) as f64 * 8.0) / (ul_secs * 1_000_000.0);

    on_progress(SpeedTestProgress {
        phase: SpeedTestPhase::Done,
        progress: 1.0,
        live_mbps: final_dl_mbps,
        ping_ms: ping_avg,
        jitter_ms: jitter_val,
        download_mbps: Some(final_dl_mbps),
        upload_mbps: Some(final_ul_mbps),
        server_info,
        error_message: None,
        waveform,
    });
}

fn compute_jitter(rtts: &[f64]) -> Option<f64> {
    let slice = if rtts.len() > 3 { &rtts[1..] } else { rtts };
    if slice.len() < 2 {
        return Some(0.0);
    }
    let mut diff_sum = 0.0;
    for w in slice.windows(2) {
        diff_sum += (w[1] - w[0]).abs();
    }
    Some(diff_sum / (slice.len() - 1) as f64)
}

use std::io::Write;

use crate::config::RenderConfig;
use crate::errors::CliError;
use crate::render::{RenderOutcome, RenderReport, RenderRequest, render, render_sequence, write_png};

/// Exit status when the shader itself is at fault.
pub const SHADER_ERROR_EXIT: i32 = 3;

/// Renders one frame to a PNG and prints a one-line JSON [`RenderReport`].
///
/// The server runs this as a child process for every screenshot, so a shader
/// that hangs the GPU can be killed without taking the server down.
pub fn render_command<W1: Write, W2: Write>(
    args: RenderConfig,
    out: &mut W1,
    _err: &mut W2,
) -> Result<(), CliError> {
    let source = std::fs::read_to_string(&args.shader).map_err(|e| {
        CliError::RuntimeError(format!("could not read {}: {e}", args.shader.display()))
    })?;
    let times = match args.times.as_deref() {
        None => Vec::new(),
        Some(list) => list
            .split(',')
            .map(|t| t.trim().parse::<f32>())
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| CliError::RuntimeError(format!("--times must be numbers separated by commas: {e}")))?,
    };
    let request = RenderRequest {
        source,
        time: args.time,
        times,
        width: args.width,
        height: args.height,
        device: args.render_device,
        egl_library: args.egl_library,
    };
    if let Some(seconds) = args.video_seconds {
        let report = video(&request, seconds, args.fps, &args.ffmpeg, &args.out)?;
        let failed = matches!(report, RenderReport::ShaderError { .. });
        let line = serde_json::to_string(&report).map_err(|e| CliError::RuntimeError(e.to_string()))?;
        writeln!(out, "{line}")?;
        if failed {
            out.flush()?;
            std::process::exit(SHADER_ERROR_EXIT);
        }
        return Ok(());
    }
    let outcome = render(&request)?;

    let (report, failed) = match outcome {
        RenderOutcome::Frame(frame) => {
            write_png(&args.out, &frame)?;
            (RenderReport::Ok(frame.stats), false)
        }
        RenderOutcome::ShaderError(log) => (RenderReport::ShaderError { log }, true),
    };
    let line = serde_json::to_string(&report).map_err(|e| CliError::RuntimeError(e.to_string()))?;
    writeln!(out, "{line}")?;
    if failed {
        out.flush()?;
        std::process::exit(SHADER_ERROR_EXIT);
    }
    Ok(())
}

/// Renders `seconds` of the shader and encodes it as H.264 in an MP4 by
/// piping raw frames to ffmpeg.
fn video(
    request: &RenderRequest,
    seconds: f32,
    fps: u32,
    ffmpeg: &str,
    out: &std::path::Path,
) -> Result<RenderReport, CliError> {
    use std::process::{Command, Stdio};
    let fail = |msg: String| CliError::RuntimeError(msg);

    if !(1..=120).contains(&fps) {
        return Err(fail("--fps must be between 1 and 120".into()));
    }
    if !seconds.is_finite() || seconds <= 0.0 || seconds > 600.0 {
        return Err(fail("--video-seconds must be more than 0 and at most 600".into()));
    }
    // yuv420p, which every player handles, halves the colour planes.
    if request.width % 2 != 0 || request.height % 2 != 0 {
        return Err(fail("a video needs an even width and height".into()));
    }
    let frames = ((seconds * fps as f32).round() as u32).max(1);

    let mut child = Command::new(ffmpeg)
        .args(["-loglevel", "error", "-y", "-f", "rawvideo", "-pix_fmt", "rgba"])
        .args(["-s", &format!("{}x{}", request.width, request.height)])
        .args(["-r", &fps.to_string(), "-i", "-", "-an"])
        .args(["-c:v", "libx264", "-preset", "medium", "-crf", "17", "-pix_fmt", "yuv420p"])
        .args(["-movflags", "+faststart"])
        .arg(out)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| fail(format!("could not start ffmpeg ('{ffmpeg}'): {e}. Install it or set SHADER_BENCH_FFMPEG")))?;
    let mut stdin = child.stdin.take().expect("stdin was piped");

    let drawn = render_sequence(request, fps, frames, &mut |frame| {
        stdin.write_all(frame).map_err(|e| anyhow::anyhow!("ffmpeg stopped reading frames: {e}"))
    });
    drop(stdin);
    let stats = match drawn {
        Ok(Ok(stats)) => stats,
        Ok(Err(log)) => {
            let _ = child.kill();
            let _ = child.wait();
            return Ok(RenderReport::ShaderError { log });
        }
        Err(e) => {
            // If ffmpeg quit, its own message is the useful one.
            let output = child.wait_with_output().ok();
            let said = output.map(|o| String::from_utf8_lossy(&o.stderr).trim().to_string()).unwrap_or_default();
            return Err(fail(if said.is_empty() { e.to_string() } else { format!("ffmpeg failed: {said}") }));
        }
    };
    let output = child.wait_with_output().map_err(|e| fail(format!("ffmpeg did not finish: {e}")))?;
    if !output.status.success() {
        return Err(fail(format!("ffmpeg failed: {}", String::from_utf8_lossy(&output.stderr).trim())));
    }
    Ok(RenderReport::Ok(stats))
}

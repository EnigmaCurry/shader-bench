//! Runs `shader-bench render` as a child process.
//!
//! A separate process per frame costs a few tens of milliseconds and buys
//! two things: a shader that hangs the GPU is killed on a timeout, and a
//! driver crash takes down the child rather than the server.

use std::process::Stdio;
use std::time::Duration;

use anyhow::{Context, Result};
use tokio::process::Command;

use super::RenderSettings;
use crate::render::{FrameStats, RenderReport};

pub enum Rendered {
    Frame { stats: FrameStats, png: Vec<u8> },
    /// The shader does not compile; the driver's log.
    ShaderError(String),
    /// The renderer timed out or crashed on this shader.
    Failed(String),
}

pub async fn render(
    settings: &RenderSettings,
    source: &str,
    time: f32,
    width: u32,
    height: u32,
) -> Result<Rendered> {
    render_times(settings, source, &[time], width, height).await
}

/// Renders one frame, or with several times a filmstrip whose frames are
/// each `width` x `height`.
pub async fn render_times(
    settings: &RenderSettings,
    source: &str,
    times: &[f32],
    width: u32,
    height: u32,
) -> Result<Rendered> {
    let times = times.iter().map(f32::to_string).collect::<Vec<_>>().join(",");
    run(settings, source, "frame.png", &["--times", &times], width, height, settings.timeout).await
}

/// How long a video export may take before it is stopped.
const VIDEO_TIMEOUT: Duration = Duration::from_secs(900);

/// Renders `seconds` of the shader from iTime 0 as an MP4. The bytes come
/// back in `Rendered::Frame::png`.
pub async fn render_video(
    settings: &RenderSettings,
    source: &str,
    seconds: f32,
    fps: u32,
    width: u32,
    height: u32,
) -> Result<Rendered> {
    let args = ["--video-seconds", &seconds.to_string(), "--fps", &fps.to_string()];
    run(settings, source, "clip.mp4", &args, width, height, VIDEO_TIMEOUT).await
}

async fn run(
    settings: &RenderSettings,
    source: &str,
    out_name: &str,
    mode: &[&str],
    width: u32,
    height: u32,
    timeout: Duration,
) -> Result<Rendered> {
    let dir = tempfile::tempdir().context("could not create a temp dir for rendering")?;
    let shader_path = dir.path().join("shader.glsl");
    let png_path = dir.path().join(out_name);
    tokio::fs::write(&shader_path, source).await?;

    let mut cmd = Command::new(&settings.exe);
    cmd.arg("render")
        .arg(&shader_path)
        .arg("--out")
        .arg(&png_path)
        .args(mode)
        .arg("--width")
        .arg(width.to_string())
        .arg("--height")
        .arg(height.to_string())
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    if let Some(device) = &settings.device {
        cmd.arg("--render-device").arg(device);
    }
    if let Some(library) = &settings.egl_library {
        cmd.arg("--egl-library").arg(library);
    }

    let child = cmd.spawn().context("could not start the renderer")?;
    let output = match tokio::time::timeout(timeout, child.wait_with_output()).await {
        Ok(output) => output.context("renderer did not run")?,
        // Dropping the future drops the child, which kills it.
        Err(_) => {
            return Ok(Rendered::Failed(format!(
                "rendering took longer than {} seconds and was stopped; the shader is too slow \
                 (reduce loop counts or ray-march steps)",
                timeout.as_secs()
            )));
        }
    };

    let stdout = String::from_utf8_lossy(&output.stdout);
    let report = stdout
        .lines()
        .rev()
        .find_map(|line| serde_json::from_str::<RenderReport>(line).ok());
    match report {
        Some(RenderReport::Ok(stats)) => {
            let png = tokio::fs::read(&png_path).await.context("renderer wrote no image")?;
            Ok(Rendered::Frame { stats, png })
        }
        Some(RenderReport::ShaderError { log }) => Ok(Rendered::ShaderError(log)),
        None => {
            let stderr = String::from_utf8_lossy(&output.stderr);
            let last = stderr.lines().rev().find(|l| !l.trim().is_empty()).unwrap_or("no output");
            Ok(Rendered::Failed(format!("the renderer failed ({}): {last}", output.status)))
        }
    }
}

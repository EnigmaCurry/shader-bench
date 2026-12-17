//! Runs `shader-bench render` as a child process.
//!
//! A separate process per frame costs a few tens of milliseconds and buys
//! two things: a shader that hangs the GPU is killed on a timeout, and a
//! driver crash takes down the child rather than the server.

use std::process::Stdio;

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
    let dir = tempfile::tempdir().context("could not create a temp dir for rendering")?;
    let shader_path = dir.path().join("shader.glsl");
    let png_path = dir.path().join("frame.png");
    tokio::fs::write(&shader_path, source).await?;

    let mut cmd = Command::new(&settings.exe);
    cmd.arg("render")
        .arg(&shader_path)
        .arg("--out")
        .arg(&png_path)
        .arg("--times")
        .arg(times.iter().map(f32::to_string).collect::<Vec<_>>().join(","))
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
    let output = match tokio::time::timeout(settings.timeout, child.wait_with_output()).await {
        Ok(output) => output.context("renderer did not run")?,
        // Dropping the future drops the child, which kills it.
        Err(_) => {
            return Ok(Rendered::Failed(format!(
                "rendering took longer than {} seconds and was stopped; the shader is too slow \
                 (reduce loop counts or ray-march steps)",
                settings.timeout.as_secs()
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

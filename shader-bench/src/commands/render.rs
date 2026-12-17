use std::io::Write;

use crate::config::RenderConfig;
use crate::errors::CliError;
use crate::render::{RenderOutcome, RenderReport, RenderRequest, render, write_png};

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
    let outcome = render(&RenderRequest {
        source,
        time: args.time,
        times,
        width: args.width,
        height: args.height,
        device: args.render_device,
        egl_library: args.egl_library,
    })?;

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

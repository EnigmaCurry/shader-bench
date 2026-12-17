use std::path::PathBuf;

use conf::Conf;
use serde::{Deserialize, Serialize};

#[derive(Conf, Debug, Clone, Serialize, Deserialize)]
#[conf(serde)]
pub struct BenchConfig {
    /// DRM node of the GPU that renders screenshots, e.g. /dev/dri/renderD128.
    /// Unset lets Mesa choose, which may be the card the model is running on.
    #[arg(long = "render-device", env = "RENDER_DEVICE")]
    pub render_device: Option<PathBuf>,

    /// EGL library the renderer loads (libglvnd's libEGL.so.1). Unset
    /// searches the library path, then /nix/store.
    #[arg(long = "egl-library", env = "EGL_LIBRARY")]
    pub egl_library: Option<PathBuf>,

    /// Seconds a single frame may take before the renderer is killed.
    #[arg(long = "render-timeout-secs", env = "RENDER_TIMEOUT_SECS")]
    #[conf(default(20u64))]
    pub render_timeout_secs: u64,
}

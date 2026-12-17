use std::path::PathBuf;

use app_macros::app_conf_root;
use conf::Conf;

// app_macros::app_conf_root hard-codes the app prefix for env vars:
app_conf_root! {
    pub struct RenderConfig {
        /// Fragment shader source file (defines `mainImage`).
        #[conf(pos, serde(skip))]
        pub shader: PathBuf,

        /// PNG file to write.
        #[arg(long, short = 'o')]
        pub out: PathBuf,

        /// Value of iTime, in seconds.
        #[arg(long, short = 't')]
        #[conf(default(0.0f32))]
        pub time: f32,

        /// Several values of iTime, comma separated: draws a filmstrip of
        /// those moments on one sheet, each frame at the given size.
        #[arg(long)]
        pub times: Option<String>,

        /// Write an MP4 video of this many seconds, starting at iTime 0, to
        /// --out instead of a PNG. Needs ffmpeg.
        #[arg(long = "video-seconds")]
        pub video_seconds: Option<f32>,

        /// Frames per second of the video.
        #[arg(long)]
        #[conf(default(60u32))]
        pub fps: u32,

        /// The ffmpeg program that encodes the video.
        #[arg(long, env = "FFMPEG")]
        #[conf(default("ffmpeg".to_string()))]
        pub ffmpeg: String,

        /// Image width in pixels.
        #[arg(long)]
        #[conf(default(640u32))]
        pub width: u32,

        /// Image height in pixels.
        #[arg(long)]
        #[conf(default(360u32))]
        pub height: u32,

        /// DRM node of the GPU to render on, e.g. /dev/dri/renderD128.
        /// Unset lets Mesa choose.
        #[arg(long = "render-device", env = "RENDER_DEVICE")]
        pub render_device: Option<PathBuf>,

        /// EGL library to load (libglvnd's libEGL.so.1). Unset searches the
        /// library path, then /nix/store.
        #[arg(long = "egl-library", env = "EGL_LIBRARY")]
        pub egl_library: Option<PathBuf>,
    }
}

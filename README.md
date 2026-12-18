# shader-bench

<!-- [![Crates.io](https://img.shields.io/crates/v/shader-bench?color=blue -->
<!-- )](https://crates.io/crates/shader-bench) -->
[![Coverage](https://img.shields.io/badge/Coverage-Report-purple)](https://enigmacurry.github.io/shader-bench/coverage/master/)

Benchmarks language models at writing GLSL shaders.

You develop a shader together with a model in the browser, watching it
render live, until you have a prompt that gets a good result in one
message. Then the harness gives that one prompt to a model and lets it
work alone: it writes the shader, takes screenshots of it in a headless
renderer, revises, and says when it is done. Everything along the way is
recorded in SQLite, so the same prompt can be run against another model,
quant or setting and the results compared.

This is ALPHA software in-development.

## How it works

 * **Shaders** are single GLSL ES 3.00 fragment shaders that define
   `void mainImage(out vec4 fragColor, in vec2 fragCoord)` and read
   `iResolution`, `iTime` and friends. No textures, no extra passes.
 * **Models** are any OpenAI-compatible chat endpoint with tool calling
   (llama.cpp, a gateway, a hosted API). Add them in the UI with a label
   that says what is being compared, for example the quant.
 * **Workbench** (`/`): an interactive session. Chat with the model, edit
   the code by hand, and see the shader run in a WebGL2 canvas. Any
   message can be saved as a benchmark prompt.
 * **Benchmark runs** (`/runs`): queue N runs of a saved prompt against a
   model. The model has four tools: `set_shader` (returns the compile
   log), `screenshot` (renders at a chosen `iTime`), `filmstrip` (several
   moments side by side in one labelled image, to check motion) and `done`. Runs go
   one at a time so they do not share the GPU.
 * **Cloud models**: a server entry chooses its API. "Chat completions"
   covers llama.cpp, gateways and most cloud endpoints, including
   Anthropic's OpenAI-compatible one. "Responses" is OpenAI's
   `/v1/responses`, which its reasoning models need in order to use tools.
 * **Edit tool**: a per-run switch offers the model `edit_shader`, which
   replaces exact pieces of the shader text instead of writing all of it
   again. Runs with and without it are compared separately, with the
   number of edits and how many did not apply.
 * **Reference images**: attach up to four images to a workbench message
   (button or paste) or to a benchmark prompt, to show the model what you
   are after. They need a model server with vision on. The browser scales
   them to 1024 pixels on the longest side before upload.
 * **Video export**: under the canvas, "Download MP4" renders a chosen
   number of seconds of the shader shown (H.264, 60 fps, from `iTime` 0).
   Needs `ffmpeg` on the PATH, or `SHADER_BENCH_FFMPEG` naming it. From the
   command line: `shader-bench render shader.glsl --out clip.mp4
   --video-seconds 10`.
 * **Preset prompts** ship in `shader-bench/presets/` and are saved at
   startup. Editing one adds a new version under the same name, so earlier
   runs keep the text they were given.
 * **Screenshots** are rendered without a window through EGL, by running
   `shader-bench render` as a child process with a timeout. A model with
   vision receives the image; every model receives frame statistics
   (average colour, how much is black, contrast) as text.
 * **Recorded per run**: what the server said it was running (quant and
   context size on llama.cpp), each request's token counts, generation
   speed and time to first token, every tool call, every shader version
   with its compile log, every screenshot, how the run ended, and your
   rating and notes.

## Run it

```
nix-shell               # or install the tools listed in shell.nix
just _env_init          # creates .env from .env-dist; set the values below
just run serve
```

Settings worth changing in `.env`:

 * `SHADER_BENCH_RENDER_DEVICE`: the GPU that renders screenshots. Point
   it at a card other than the one running the model.
 * `SHADER_BENCH_NET_LISTEN_IP=127.0.0.1`: there is no login in front of
   the harness, so keep it on localhost.
 * `SHADER_BENCH_SESSION_SECURE=false` when serving plain HTTP.

Render one frame by hand:

```
just run render shader.glsl --out frame.png --time 2.5
```

The database is `data.db` under `ROOT_DIR` (`~/.local/share/shader-bench`
by default); `just sql` opens it. The tables are described in
`shader-bench/migrations/0003_bench.sql`.

## Install from source code

 * Install Rust with [rustup](https://rustup.rs/).
 * Install
   [Just](https://github.com/casey/just?tab=readme-ov-file#installation)
   (`cargo install just`)
 * Clone this git repository to your workstation.

```
just build --release
```

Find the built executable in `./target/release/shader-bench`. You can
`install` it globally on your system:

```
sudo install \
  target/release/shader-bench \
  /usr/local/bin/shader-bench
```

## Install from binary release

This project is automatically built and released by GitHub actions.
Each git tag of the format `vX.X.X` will trigger the
[release.yml](.github/workflows/release.yml) action. 

To make your first release, create the git tag `v0.1.0` and push it.
It is required that the tag exactly matches the package version in
[shader-bench/Cargo.toml](shader-bench/Cargo.toml).

For future releases, you should use the `just bump-version` and `just
release` targets (See [DEVELOPMENT.md](DEVELOPMENT.md)). These commands
will automate the steps needed to cleanly upgrade the Cargo versions
and to create a release branch + pull request.

Binaries for Linux X86_64 and AArch64 are built and included in each
release:

 * [Download the latest release](https://github.com/enigmacurry/shader-bench/releases/latest)

Docker images built for X86_64 and AArch64 are published on the GitHub
container registry (`ghcr.io`):

 * [Pull the latest Docker image](https://github.com/enigmacurry/shader-bench/pkgs/container/shader-bench)
 
## Configuration

The application uses a multi-source configuration system, consisting
of the following layers (from highest to lowest priority):

 1. **Command line arguments**. Every configuration setting has a long
    form CLI argument (e.g., `--some-setting foo`). Explicit args like
    this have the highest priority and will override the same setting
    from all other layers.

 2. **Environment variables**. Every configuration setting has an
    associated environment variable with categorization prefix (e.g,
    `CATEGORY_SOME_SETTING`). This is the preferred configuration
    style for Docker containers.

 3. **User Defaults**. The application has an optional config file in
    it's data root (`defaults.toml`). This file dynamically overrides
    the application's *default* settings and help messages.

 4. **Application defaults**. Every configuration setting has a
    default value compiled into the binary, used as a last resort.

### Application storage (stateful data)

The application needs a place to store its SQLite database files, ACME
accounts, and TLS certificates. By default, the application creates
files in `${XDG_DATA_HOME}/shader-bench`, or `${HOME}/.local/share/shader-bench`
(if no `XDG_DATA_HOME` is set) or `./shader-bench-data` (if no `HOME`
variable is set).

If you want to use a different path, or if you want to support
multiple instances of the app, you need to override the path using the
command line argument `-C PATH` or `--root-dir PATH`.

## Run

Run `shader-bench --help` to find all of the available options. Here are a
few examples of how you can run it:

### Plain HTTP

You should always use TLS, so only use plain HTTP if you are hosting
behind a reverse proxy that terminates TLS for you:

```
shader-bench serve -v \
  --net-host           shader-bench.example.org \
  --net-listen-ip      0.0.0.0 \
  --net-listen-port    8000 \
  --auth-method        username_password \
```

### Automatic self-signed TLS

```
shader-bench serve -v \
  --net-host               shader-bench.example.org \
  --net-listen-ip          0.0.0.0 \
  --net-listen-port        8443 \
  --auth-method            username_password \
  --tls-mode               self-signed
```

Note: self-signed certificates are not trusted in normal web browsers.
Use Manual TLS or ACME for production.

The above command will cache the self-signed CA and certificate files
in your data directory. If you would rather create an ephemeral
certificate, add the `--tls-self-signed-ephemeral` flag.

### Manual TLS

```
shader-bench serve -v \
  --net-host           shader-bench.example.org \
  --net-listen-ip      0.0.0.0 \
  --net-listen-port    8000 \
  --auth-method        username_password \
  --tls-mode           manual \
  --tls-cert           /path/to/some/cert.pem \
  --tls-key            /path/to/some/key.pem
```

### ACME (TLS-ALPN-01)

```
shader-bench serve -v \
  --net-host               shader-bench.example.org \
  --net-listen-ip          0.0.0.0 \
  --net-listen-port        443 \
  --auth-method            username_password \
  --tls-mode               acme \
  --tls-acme-challenge     tls-alpn-01 \
  --tls-acme-directory-url https://acme-v02.api.letsencrypt.org/directory \
  --tls-acme-email         ""
```

Note: TLS-ALPN-01 only work on port 443. So you need to run as `root`.

### ACME (DNS-01 via ACME-DNS)

```
## Register your ACME-DNS account. 
## Specify all of your domains (SANS) to get help with the CNAME records:
shader-bench acme-dns-register \
  --acme-dns-api-base      https://auth.acme-dns.io \
  --net-host  shader-bench.example.org \
  --tls-san ""

## Follow the directions in the output of acme-dns-register.
## Create the CNAME records it suggests for your domain.
## Run the `dig` command it suggests to verify the records.

## Loads ACME-DNS credentials and provisions cert on first run:
shader-bench serve -v \
  --net-host               shader-bench.example.org \
  --net-listen-ip          0.0.0.0 \
  --net-listen-port        8443 \
  --auth-method            username_password \
  --tls-mode               acme \
  --tls-acme-challenge     dns-01 \
  --tls-acme-directory-url https://acme-v02.api.letsencrypt.org/directory \
  --acme-dns-api-base      https://auth.acme-dns.io
```

See optional fields: `--tls-acme-email` if you want to set your ACME
account email address, `--tls-san` if you want additional SAN records
for your certificate.

## Write config file

If you would like to transform your command line parameters and
environment variables into a config file, you may use the `config`
command.

Here is the same ACME-DNS example as before, except instead of the
`serve` command, it is using the `config` command:

```
shader-bench config -v \
  --net-host               shader-bench.example.org \
  --net-listen-ip          0.0.0.0 \
  --net-listen-port        8443 \
  --auth-method            username_password \
  --tls-mode               acme \
  --tls-acme-challenge     dns-01 \
  --tls-acme-directory-url https://acme-v02.api.letsencrypt.org/directory \
  --acme-dns-api-base      https://auth.acme-dns.io
```

This outputs the TOML configuration to stdout:

```
## Example shader-bench config ::
## (Write this to ~/.local/share/shader-bench/defaults.toml)
## CLI options and env vars will always supercede this file.

[network]
listen_ip = "0.0.0.0"
listen_port = 8443
host = "shader-bench.example.org"

[session]
check_seconds = 60
expiry_seconds = 60480

[auth]
method = "UsernamePassword"

[tls]
mode = "Acme"
sans = []
acme_challenge = "Dns01"
acme_directory_url = "https://acme-v02.api.letsencrypt.org/directory"
self_signed_ephemeral = false
acme_dns_api_base = "https://auth.acme-dns.io"
```

If you write this to `~/.local/share/shader-bench/defaults.toml`, then you
can drop all the command line arguments and then just run `shader-bench
serve` to use it.

## Development

See [DEVELOPMENT.md](DEVELOPMENT.md)

## Shell completion

To set up tab completion in your favorite shell:

### Bash

Put this in your `~/.bashrc` or similar:

```
## Enable completion for Bash:
source <(shader-bench completions bash)
```

### Zsh

Put this in your `~/.zshrc` or similar:

```
# Enable completion for Zsh:
source <(shader-bench completions zsh)
```

### Fish

Put this in your `~/.config/fish/config.fish` or similar:

```
# Enable completion for Fish:
shader-bench completions fish > ~/.config/fish/completions/shader-bench.fish
```

## Diff current project with the template

Sometimes it's useful to show all of the changes to the project since
the template was initialized. When you created the project from the
template, it created the first commit containing all of the template
files. You can use git diff to figure out the changeset. The Justfile
wraps these commands for you:

```
## List only the names of the files added/modified since init:
just template-changelog

## List the full diff between the current state and first commit:
just template-diff

## List the differences of a couple of files:
just template-diff Cargo.toml README.md
```

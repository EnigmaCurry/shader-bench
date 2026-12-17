<script lang="ts" module>
  // The GLSL the server wraps a shader in. Fetched once, so this view
  // compiles the same text as the headless renderer.
  let wrapperPromise: Promise<{ vertex: string; prelude: string; epilogue: string }> | null = null;
  function loadWrapper() {
    wrapperPromise ??= fetch("/api/bench/wrapper")
      .then((r) => r.json())
      .then((j) => j.data);
    return wrapperPromise;
  }
</script>

<script lang="ts">
  import { onMount } from "svelte";

  let {
    source = "",
    width = 640,
    height = 360,
  }: { source?: string; width?: number; height?: number } = $props();

  let canvas: HTMLCanvasElement;
  let gl: WebGL2RenderingContext | null = null;
  let wrapper: { vertex: string; prelude: string; epilogue: string } | null = null;
  let program: WebGLProgram | null = null;
  let uniforms: Record<string, WebGLUniformLocation | null> = {};

  let error = $state("");
  let unsupported = $state(false);
  let paused = $state(false);
  let time = $state(0);
  let fps = $state(0);

  let last = 0;
  let frame = 0;
  let raf = 0;
  let fpsFrames = 0;
  let fpsSince = 0;

  function compile(kind: number, text: string): WebGLShader {
    const shader = gl!.createShader(kind)!;
    gl!.shaderSource(shader, text);
    gl!.compileShader(shader);
    if (!gl!.getShaderParameter(shader, gl!.COMPILE_STATUS)) {
      const log = gl!.getShaderInfoLog(shader) ?? "compile failed";
      gl!.deleteShader(shader);
      throw new Error(log);
    }
    return shader;
  }

  // Builds a program for `text`. On failure the previous program keeps
  // running and the log is shown over it.
  function build(text: string) {
    if (!gl || !wrapper) return;
    if (!text.trim()) {
      error = "";
      program = null;
      return;
    }
    try {
      const vs = compile(gl.VERTEX_SHADER, wrapper.vertex);
      const fs = compile(gl.FRAGMENT_SHADER, `${wrapper.prelude}${text}\n${wrapper.epilogue}`);
      const next = gl.createProgram()!;
      gl.attachShader(next, vs);
      gl.attachShader(next, fs);
      gl.linkProgram(next);
      if (!gl.getProgramParameter(next, gl.LINK_STATUS)) {
        throw new Error(gl.getProgramInfoLog(next) ?? "link failed");
      }
      if (program) gl.deleteProgram(program);
      program = next;
      uniforms = {};
      for (const name of ["iResolution", "iTime", "iTimeDelta", "iFrameRate", "iFrame", "iMouse", "iDate"]) {
        uniforms[name] = gl.getUniformLocation(next, name);
      }
      error = "";
    } catch (e) {
      error = String((e as Error).message ?? e).trim();
    }
  }

  function draw(now: number) {
    raf = requestAnimationFrame(draw);
    const dt = last ? (now - last) / 1000 : 0;
    last = now;
    if (!paused) time += dt;
    if (!gl) return;

    fpsFrames++;
    if (now - fpsSince > 1000) {
      fps = Math.round((fpsFrames * 1000) / (now - fpsSince));
      fpsFrames = 0;
      fpsSince = now;
    }

    gl.viewport(0, 0, canvas.width, canvas.height);
    if (!program) {
      gl.clearColor(0, 0, 0, 1);
      gl.clear(gl.COLOR_BUFFER_BIT);
      return;
    }
    gl.useProgram(program);
    gl.uniform3f(uniforms.iResolution, canvas.width, canvas.height, 1);
    gl.uniform1f(uniforms.iTime, time);
    gl.uniform1f(uniforms.iTimeDelta, dt || 1 / 60);
    gl.uniform1f(uniforms.iFrameRate, fps || 60);
    gl.uniform1i(uniforms.iFrame, frame++);
    gl.uniform4f(uniforms.iMouse, 0, 0, 0, 0);
    gl.uniform4f(uniforms.iDate, 2026, 0, 1, time);
    gl.drawArrays(gl.TRIANGLES, 0, 3);
  }

  onMount(() => {
    gl = canvas.getContext("webgl2", { antialias: false, preserveDrawingBuffer: false });
    if (!gl) {
      unsupported = true;
      return;
    }
    gl.bindVertexArray(gl.createVertexArray());
    loadWrapper().then((w) => {
      wrapper = w;
      build(source);
    });
    raf = requestAnimationFrame(draw);
    return () => cancelAnimationFrame(raf);
  });

  // Recompile whenever the source changes.
  $effect(() => {
    build(source);
  });

  export function restart() {
    time = 0;
    frame = 0;
  }
</script>

<div class="overflow-hidden rounded-lg border border-border bg-black">
  <div class="relative" style="aspect-ratio: {width} / {height};">
    <canvas bind:this={canvas} {width} {height} class="absolute inset-0 h-full w-full"></canvas>
    {#if unsupported}
      <p class="absolute inset-0 grid place-items-center p-4 text-sm text-muted-foreground">
        This browser has no WebGL2, so there is no live view.
      </p>
    {:else if error}
      <pre
        class="absolute inset-x-0 bottom-0 max-h-[60%] overflow-auto bg-red-950/90 p-2 font-mono text-xs whitespace-pre-wrap text-red-200">{error}</pre>
    {/if}
  </div>
  <div class="flex items-center gap-2 border-t border-border bg-card px-2 py-1 text-xs text-muted-foreground">
    <button class="rounded px-2 py-0.5 hover:bg-muted" onclick={() => (paused = !paused)}>
      {paused ? "Play" : "Pause"}
    </button>
    <button class="rounded px-2 py-0.5 hover:bg-muted" onclick={restart}>Restart</button>
    <input
      type="range"
      min="0"
      max="30"
      step="0.01"
      value={Math.min(time, 30)}
      oninput={(e) => (time = Number(e.currentTarget.value))}
      class="min-w-0 flex-1"
      aria-label="Time"
    />
    <span class="w-16 text-right tabular-nums">{time.toFixed(2)} s</span>
    <span class="w-14 text-right tabular-nums">{fps} fps</span>
  </div>
</div>

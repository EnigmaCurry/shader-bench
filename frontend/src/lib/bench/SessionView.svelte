<script lang="ts">
  import { onDestroy, tick } from "svelte";
  import ShaderCanvas from "./ShaderCanvas.svelte";
  import ImageAttach from "./ImageAttach.svelte";
  import { api, editToolOf, apiBlob, contextOf, count, duration, parseJson, quantOf, STATUS_LABEL, statusClass } from "./api";

  let { id, onchange }: { id: number; onchange?: () => void } = $props();

  let detail = $state<any>(null);
  let loadError = $state("");
  let actionError = $state("");

  // Text of the answer being generated right now.
  let liveReasoning = $state("");
  let liveContent = $state("");
  // Tool calls being written right now: name and the JSON arguments so far.
  let liveTools = $state<{ name: string; args: string }[]>([]);

  // Progress of the request in flight, counted from the stream as it
  // arrives. One chunk is about one token, so the figures are estimates
  // until the request finishes and the server's own numbers replace them.
  let live = $state({ tokens: 0, requestStart: 0, firstToken: 0, lastToken: 0, turnStart: 0 });
  let now = $state(0);
  let ticker: ReturnType<typeof setInterval> | null = null;

  const liveRate = $derived(
    live.tokens > 1 && live.lastToken > live.firstToken ? ((live.tokens - 1) * 1000) / (live.lastToken - live.firstToken) : null,
  );

  // Which shader version the canvas and editor show. null follows the newest.
  let pinnedShaderId = $state<number | null>(null);
  let editorText = $state("");
  let editorBase = $state("");
  let canvasSource = $state("");

  let draft = $state("");
  // Reference images attached to the message being written.
  let draftImages = $state<number[]>([]);
  let attach = $state<ImageAttach>();
  let sending = $state(false);
  let rating = $state<number | null>(null);
  let notes = $state("");
  let title = $state("");
  let reviewSaved = $state(false);

  let timeline: HTMLDivElement | undefined = $state();
  let source: EventSource | null = null;
  let refreshTimer: ReturnType<typeof setTimeout> | null = null;
  let compileTimer: ReturnType<typeof setTimeout> | null = null;

  const session = $derived(detail?.session);
  const interactive = $derived(session?.kind === "interactive");
  const busy = $derived(session?.status === "running" || session?.status === "queued");
  const params = $derived(parseJson(session?.params) ?? {});
  const shaders = $derived<any[]>(detail?.shaders ?? []);
  const shownShader = $derived(
    pinnedShaderId != null
      ? shaders.find((s) => s.id === pinnedShaderId)
      : (shaders.findLast((s) => s.compiled) ?? shaders.at(-1)),
  );
  const dirty = $derived(editorText !== editorBase);

  // The conversation as rows to draw. Tool results are matched to the
  // recorded tool calls by position: both are stored in call order.
  const rows = $derived.by(() => {
    if (!detail) return [];
    const out: any[] = [];
    // A tool result names its recorded call. Results stored before that
    // was recorded are matched by position, both being in call order.
    const callById = new Map<number, any>(detail.tool_calls.map((c: any) => [c.id, c]));
    let toolIndex = 0;
    for (const m of detail.messages) {
      const body = m.body ?? {};
      if (body.role === "user") {
        if (Array.isArray(body.content)) {
          // The harness's own screenshot-carrying message repeats what
          // the tool result already shows.
          if (body.content.some((p: any) => p.type === "screenshot")) continue;
          out.push({
            kind: "user",
            id: m.id,
            text: body.content.find((p: any) => p.type === "text")?.text ?? "",
            images: body.content.filter((p: any) => p.type === "image").map((p: any) => p.id),
          });
          continue;
        }
        out.push({ kind: "user", id: m.id, text: body.content, images: [] });
      } else if (body.role === "assistant") {
        out.push({
          kind: "assistant",
          id: m.id,
          text: body.content ?? "",
          reasoning: body.reasoning_content ?? "",
          calls: (body.tool_calls ?? []).map((c: any) => ({
            name: c.function?.name,
            args: parseJson(c.function?.arguments) ?? {},
          })),
        });
      } else if (body.role === "tool") {
        const byPosition = detail.tool_calls[toolIndex++];
        out.push({ kind: "tool", id: m.id, text: body.content, call: body.harness_call != null ? callById.get(body.harness_call) : byPosition });
      }
    }
    return out;
  });

  async function load() {
    // The session this answer is for. If another one is selected before
    // it arrives, the answer belongs to a session no longer on show and
    // must not be drawn.
    const wanted = id;
    try {
      const fresh = await api(`/sessions/${wanted}`);
      if (wanted !== id || fresh?.session?.id !== id) return;
      const firstLoad = !detail;
      detail = fresh;
      loadError = "";
      if (firstLoad) {
        rating = fresh.session.rating;
        notes = fresh.session.notes;
        title = fresh.session.title;
      }
      if (!busyStatus(fresh.session.status)) {
        liveReasoning = "";
        liveContent = "";
        liveTools = [];
      } else if (firstLoad && fresh.live) {
        // Opened mid-turn: start the counters from where the server is.
        const t = performance.now();
        live = {
          tokens: fresh.live.tokens ?? 0,
          turnStart: t - (fresh.live.turn_ms ?? 0),
          requestStart: fresh.live.request_ms != null ? t - fresh.live.request_ms : 0,
          firstToken:
            fresh.live.request_ms != null && fresh.live.first_token_ms != null
              ? t - fresh.live.request_ms + fresh.live.first_token_ms
              : 0,
          lastToken: fresh.live.tokens ? t : 0,
        };
      }
    } catch (e) {
      if (wanted === id) loadError = String((e as Error).message);
    }
  }

  function busyStatus(status: string) {
    return status === "running" || status === "queued";
  }

  function scheduleLoad() {
    if (refreshTimer) return;
    refreshTimer = setTimeout(async () => {
      refreshTimer = null;
      await load();
      onchange?.();
    }, 150);
  }

  function connect() {
    source?.close();
    source = new EventSource(`/api/bench/events?session=${id}`);
    source.addEventListener("delta", (e) => {
      const data = JSON.parse((e as MessageEvent).data).data;
      if (data.reasoning) liveReasoning += data.reasoning;
      if (data.content) liveContent += data.content;
      if (data.tool) {
        const i = data.tool.index ?? 0;
        while (liveTools.length <= i) liveTools.push({ name: "", args: "" });
        if (data.tool.name) liveTools[i].name += data.tool.name;
        liveTools[i].args += data.tool.arguments ?? "";
      }
      const t = performance.now();
      if (!live.firstToken) live.firstToken = t;
      live.lastToken = t;
      live.tokens++;
      scrollDown();
    });
    source.addEventListener("message", () => {
      liveReasoning = "";
      liveContent = "";
      liveTools = [];
      scheduleLoad();
    });
    source.addEventListener("request", (e) => {
      const data = JSON.parse((e as MessageEvent).data).data;
      if (data.state === "started") {
        const t = performance.now();
        live = { ...live, tokens: 0, requestStart: t, firstToken: 0, lastToken: 0, turnStart: live.turnStart || t };
      }
      scheduleLoad();
    });
    source.addEventListener("status", (e) => {
      const data = JSON.parse((e as MessageEvent).data).data;
      if (data.status === "running") live = { tokens: 0, requestStart: 0, firstToken: 0, lastToken: 0, turnStart: performance.now() };
      scheduleLoad();
    });
    source.addEventListener("tool", scheduleLoad);
  }

  async function scrollDown() {
    if (!timeline) return;
    const nearBottom = timeline.scrollHeight - timeline.scrollTop - timeline.clientHeight < 160;
    await tick();
    if (nearBottom) timeline.scrollTop = timeline.scrollHeight;
  }

  // Switching sessions starts over.
  $effect(() => {
    void id;
    detail = null;
    pinnedShaderId = null;
    editorText = editorBase = canvasSource = "";
    liveReasoning = liveContent = draft = actionError = "";
    draftImages = [];
    filled = "";
    promptRow = null;
    promptNotice = videoError = loadError = "";
    if (refreshTimer) {
      clearTimeout(refreshTimer);
      refreshTimer = null;
    }
    liveTools = [];
    live = { tokens: 0, requestStart: 0, firstToken: 0, lastToken: 0, turnStart: 0 };
    load().then(scrollDown);
    loadPrompts();
    connect();
  });

  // A clock for the live readout, only while something is running.
  $effect(() => {
    if (busy && !ticker) {
      now = performance.now();
      ticker = setInterval(() => (now = performance.now()), 250);
    } else if (!busy && ticker) {
      clearInterval(ticker);
      ticker = null;
    }
  });

  // What the model is writing into a tool call, readable: for set_shader
  // the GLSL itself, pulled out of the half-finished JSON.
  function liveToolText(tool: { name: string; args: string }): string {
    if (tool.name !== "set_shader") return tool.args;
    const start = tool.args.search(/"source"\s*:\s*"/);
    if (start < 0) return "";
    const raw = tool.args.slice(tool.args.indexOf('"', tool.args.indexOf(":", start)) + 1);
    return raw
      .replace(/\\(n|t|"|\\|\/)/g, (_, c) => (c === "n" ? "\n" : c === "t" ? "\t" : c))
      .replace(/"\s*}?\s*$/, "");
  }

  const seconds = (ms: number) => `${(ms / 1000).toFixed(1)} s`;

  // Show a newly selected or newly written shader, unless the person has
  // unsaved edits of their own in the editor.
  $effect(() => {
    const next = shownShader?.source ?? "";
    if (next !== editorBase && !dirty) {
      editorBase = next;
      editorText = next;
      canvasSource = next;
    }
  });

  $effect(() => {
    void rows.length;
    scrollDown();
  });

  onDestroy(() => {
    source?.close();
    if (refreshTimer) clearTimeout(refreshTimer);
    if (compileTimer) clearTimeout(compileTimer);
    if (ticker) clearInterval(ticker);
  });

  function onEdit() {
    if (compileTimer) clearTimeout(compileTimer);
    compileTimer = setTimeout(() => (canvasSource = editorText), 300);
  }

  function revert() {
    editorText = editorBase;
    canvasSource = editorBase;
  }

  async function send() {
    if (!draft.trim() || sending) return;
    sending = true;
    actionError = "";
    try {
      let shaderId: number | undefined;
      if (dirty) {
        const saved = await api(`/sessions/${id}/shader`, { source: editorText });
        shaderId = saved.id;
        editorBase = editorText;
        pinnedShaderId = null;
      }
      await api(`/sessions/${id}/messages`, { text: draft, shader_id: shaderId, images: draftImages });
      draft = "";
      draftImages = [];
      await load();
      scrollDown();
    } catch (e) {
      actionError = String((e as Error).message);
    } finally {
      sending = false;
    }
  }

  async function stop() {
    try {
      await api(`/sessions/${id}/stop`, {});
    } catch (e) {
      actionError = String((e as Error).message);
    }
  }

  async function saveReview() {
    try {
      await api(`/sessions/${id}`, { rating, notes, title });
      reviewSaved = true;
      setTimeout(() => (reviewSaved = false), 1500);
      onchange?.();
    } catch (e) {
      actionError = String((e as Error).message);
    }
  }

  function callLabel(call: any): string {
    if (call.name === "set_shader") {
      const lines = String(call.args.source ?? "").split("\n").length;
      return `set_shader · ${lines} lines`;
    }
    if (call.name === "edit_shader") {
      const n = Array.isArray(call.args.edits) ? call.args.edits.length : 1;
      return `edit_shader · ${n} edit${n === 1 ? "" : "s"}`;
    }
    if (call.name === "screenshot") return `screenshot · iTime ${call.args.time ?? 0} s`;
    if (call.name === "filmstrip") {
      if (Array.isArray(call.args.times)) return `filmstrip · iTime ${call.args.times.join(", ")} s`;
      return `filmstrip · ${call.args.frames ?? 6} frames, iTime ${call.args.start ?? 0} to ${call.args.end ?? "?"} s`;
    }
    if (call.name === "done") return "done";
    return call.name ?? "tool";
  }

  // Video export of the shader on the canvas.
  let videoSeconds = $state(10);
  let videoSize = $state("1280x720");
  let videoBusy = $state(false);
  let videoError = $state("");

  async function exportVideo() {
    videoError = "";
    videoBusy = true;
    try {
      const [width, height] = videoSize.split("x").map(Number);
      const blob = await apiBlob("/video", { source: canvasSource, seconds: Number(videoSeconds), fps: 60, width, height });
      const link = document.createElement("a");
      link.href = URL.createObjectURL(blob);
      link.download = `shader-${session?.id ?? "x"}-${videoSeconds}s.mp4`;
      link.click();
      setTimeout(() => URL.revokeObjectURL(link.href), 60_000);
    } catch (e) {
      videoError = String((e as Error).message);
    } finally {
      videoBusy = false;
    }
  }

  // Saved prompts, to fill the message box from.
  let prompts = $state<any[]>([]);
  // The text last filled in from a saved prompt, so picking another one
  // replaces it instead of piling up.
  let filled = "";

  async function loadPrompts() {
    try {
      prompts = await api("/prompts");
    } catch {
      // The list is a convenience; the composer works without it.
    }
  }

  function fillFrom(promptId: number) {
    const prompt = prompts.find((p) => p.id === promptId);
    const body = prompt?.body;
    if (!body) return;
    // The prompt's reference images come with it.
    const images: number[] = parseJson(prompt.images) ?? [];
    draftImages = [...new Set([...draftImages, ...images])].slice(0, 4);
    // Replace an empty box or a prompt put there by this menu; keep
    // anything the person typed and add the prompt after it.
    draft = !draft.trim() || draft === filled ? body : `${draft.trimEnd()}\n\n${body}`;
    filled = draft === body ? body : "";
  }

  // Saving a message as a benchmark prompt: which row is being named, and
  // what happened.
  let promptRow = $state<number | null>(null);
  let promptName = $state("");
  let promptNotice = $state("");

  // The person's own words, without the note the harness adds in front
  // when they had edited the shader by hand.
  function ownText(text: string): string {
    return text.replace(/^\[harness\] The user edited the shader by hand[\s\S]*?\n```\n\n/, "");
  }

  async function savePrompt(text: string, images: number[]) {
    if (!promptName.trim()) return;
    try {
      await api("/prompts", { name: promptName, body: ownText(text), images });
      promptNotice = `Saved as "${promptName.trim()}". Run it from Benchmark runs.`;
      promptRow = null;
      promptName = "";
      loadPrompts();
    } catch (e) {
      promptNotice = String((e as Error).message);
    }
  }

  function onComposerKey(e: KeyboardEvent) {
    if (e.key === "Enter" && (e.ctrlKey || e.metaKey)) {
      e.preventDefault();
      send();
    }
  }
</script>

{#if loadError}
  <p class="p-4 text-sm text-red-300">Could not load this session: {loadError}</p>
{:else if !detail}
  <p class="p-4 text-sm text-muted-foreground">Loading…</p>
{:else}
  <div class="grid h-full min-h-0 grid-cols-1 gap-4 lg:grid-cols-2">
    <!-- Conversation -->
    <section class="flex min-h-0 flex-col rounded-lg border border-border bg-card">
      <header class="flex flex-wrap items-center gap-2 border-b border-border px-3 py-2 text-sm">
        <span class="rounded px-2 py-0.5 text-xs font-medium {statusClass(session.status)}">
          {STATUS_LABEL[session.status] ?? session.status}
        </span>
        <span class="font-medium">{session.model}</span>
        <span class="text-muted-foreground">
          {quantOf(session) || session.endpoint_name}
          {contextOf(session) ? ` · ${count(contextOf(session))} ctx` : ""}
          {session.vision ? "" : " · text only"}
        </span>
        {#if busy}
          <button class="ml-auto rounded bg-red-500/15 px-2 py-0.5 text-xs text-red-300 hover:bg-red-500/25" onclick={stop}>
            Stop
          </button>
        {/if}
      </header>

      {#if session.status === "running"}
        <div
          class="flex flex-wrap gap-x-4 gap-y-1 border-b border-border bg-sky-500/5 px-3 py-1.5 text-xs text-muted-foreground tabular-nums"
          aria-live="off"
        >
          <span>Request {detail.requests.length || 1}</span>
          {#if live.firstToken}
            <span class="text-foreground">{liveRate ? `~${liveRate.toFixed(1)} tok/s` : "starting…"}</span>
            <span>~{count(live.tokens)} tokens</span>
          {:else if live.requestStart}
            <span class="text-foreground">Reading the prompt… {seconds(now - live.requestStart)}</span>
          {/if}
          {#if live.requestStart && live.firstToken}
            <span>first token after {seconds(live.firstToken - live.requestStart)}</span>
          {/if}
          {#if live.turnStart}
            <span class="ml-auto">working for {duration(now - live.turnStart)}</span>
          {/if}
        </div>
      {/if}

      <div bind:this={timeline} class="min-h-0 flex-1 space-y-3 overflow-y-auto p-3 text-sm">
        {#each rows as row (row.id)}
          {#if row.kind === "user"}
            <div class="rounded-lg bg-secondary p-3">
              <div class="whitespace-pre-wrap">{row.text}</div>
              {#if row.images.length}
                <div class="mt-2 flex flex-wrap gap-2">
                  {#each row.images as imageId}
                    <a href="/api/bench/images/{imageId}" target="_blank" rel="noreferrer">
                      <img src="/api/bench/images/{imageId}" alt="Reference" class="h-24 w-auto rounded border border-border" />
                    </a>
                  {/each}
                </div>
              {/if}
              {#if interactive}
                {#if promptRow === row.id}
                  <form
                    class="mt-2 flex items-center gap-2 text-xs"
                    onsubmit={(e) => {
                      e.preventDefault();
                      savePrompt(row.text, row.images);
                    }}
                  >
                    <input
                      bind:value={promptName}
                      placeholder="Prompt name"
                      aria-label="Prompt name"
                      class="min-w-0 flex-1 rounded border border-input bg-background px-2 py-1"
                    />
                    <button class="rounded bg-primary px-2 py-1 font-medium text-primary-foreground">Save</button>
                    <button type="button" class="rounded px-2 py-1 text-muted-foreground" onclick={() => (promptRow = null)}>Cancel</button>
                  </form>
                {:else}
                  <button
                    class="mt-2 text-xs text-muted-foreground hover:text-foreground"
                    onclick={() => {
                      promptRow = row.id;
                      promptNotice = "";
                    }}
                  >
                    Save as benchmark prompt
                  </button>
                {/if}
              {/if}
            </div>
          {:else if row.kind === "assistant"}
            <div class="space-y-2">
              {#if row.reasoning}
                <details class="text-muted-foreground">
                  <summary class="cursor-pointer text-xs select-none">Reasoning ({count(row.reasoning.length)} characters)</summary>
                  <div class="mt-1 border-l-2 border-border pl-3 text-xs whitespace-pre-wrap">{row.reasoning}</div>
                </details>
              {/if}
              {#if row.text}
                <div class="whitespace-pre-wrap">{row.text}</div>
              {/if}
              {#each row.calls as call}
                <div class="font-mono text-xs text-sky-300">→ {callLabel(call)}</div>
              {/each}
            </div>
          {:else}
            <div class="border-l-2 pl-3 text-xs {row.call?.ok === false ? 'border-red-400/60' : 'border-border'}">
              {#if row.call?.name === "set_shader" && row.call?.shader_id}
                <button
                  class="mb-1 rounded bg-muted px-2 py-0.5 hover:bg-muted/70"
                  onclick={() => (pinnedShaderId = row.call.shader_id)}
                >
                  View this version
                </button>
              {/if}
              <div class="whitespace-pre-wrap {row.call?.ok === false ? 'text-red-200' : 'text-muted-foreground'}">{row.text}</div>
              {#if row.call?.screenshot_id}
                <img
                  src="/api/bench/screenshots/{row.call.screenshot_id}.png"
                  alt="Screenshot at iTime {parseJson(row.call.arguments)?.time ?? 0} seconds"
                  class="mt-2 w-full max-w-sm rounded border border-border"
                  loading="lazy"
                />
              {/if}
            </div>
          {/if}
        {/each}

        {#if liveReasoning || liveContent || liveTools.length}
          <div class="space-y-2">
            {#if liveReasoning}
              <div class="border-l-2 border-border pl-3 text-xs whitespace-pre-wrap text-muted-foreground">{liveReasoning}</div>
            {/if}
            {#if liveContent}
              <div class="whitespace-pre-wrap">{liveContent}</div>
            {/if}
            {#each liveTools as tool}
              <div class="font-mono text-xs text-sky-300">→ {tool.name || "tool"}…</div>
              {#if liveToolText(tool)}
                <pre class="max-h-64 overflow-hidden rounded border border-border bg-background p-2 font-mono text-xs whitespace-pre-wrap text-muted-foreground"><span class="block">{liveToolText(tool).split("\n").slice(-14).join("\n")}</span></pre>
              {/if}
            {/each}
          </div>
        {:else if session.status === "running"}
          <p class="text-xs text-muted-foreground">Working…</p>
        {:else if session.status === "queued"}
          <p class="text-xs text-muted-foreground">Waiting for the model to be free…</p>
        {/if}

        {#if promptNotice}
          <p class="text-xs text-muted-foreground">{promptNotice}</p>
        {/if}
        {#if session.error}
          <p class="rounded bg-red-500/10 p-2 text-xs text-red-200">{session.error}</p>
        {/if}
        {#if session.done_summary}
          <p class="rounded bg-emerald-500/10 p-2 text-xs text-emerald-200">Model's summary: {session.done_summary}</p>
        {/if}
      </div>

      {#if interactive}
        <div class="border-t border-border p-2">
          <textarea
            bind:value={draft}
            onkeydown={onComposerKey}
            onpaste={(e) => {
              const files = [...(e.clipboardData?.files ?? [])].filter((f) => f.type.startsWith("image/"));
              if (files.length) {
                e.preventDefault();
                attach?.addFiles(files);
              }
            }}
            rows="3"
            placeholder={rows.length ? "Ask for a change…" : "Describe the shader you want…"}
            class="w-full resize-y rounded border border-input bg-background p-2 text-sm outline-none focus:border-ring"
          ></textarea>
          <div class="mt-1">
            <ImageAttach bind:this={attach} bind:ids={draftImages} />
          </div>
          <div class="mt-1 flex items-center gap-2 text-xs text-muted-foreground">
            <button
              class="rounded bg-primary px-3 py-1 text-sm font-medium text-primary-foreground disabled:opacity-50"
              disabled={busy || sending || !draft.trim()}
              onclick={send}
            >
              Send
            </button>
            <span>Ctrl+Enter</span>
            {#if prompts.length}
              <select
                class="ml-auto max-w-56 rounded border border-input bg-background px-2 py-1"
                aria-label="Fill the message from a saved prompt"
                value=""
                onchange={(e) => {
                  fillFrom(Number(e.currentTarget.value));
                  e.currentTarget.value = "";
                }}
              >
                <option value="" disabled>Use a saved prompt…</option>
                {#each prompts as p}
                  <option value={p.id}>{p.name} (v{p.id})</option>
                {/each}
              </select>
            {/if}
            {#if dirty}<span class="text-amber-300">Your edits to the shader will be sent with this message.</span>{/if}
            {#if actionError}<span class="text-red-300">{actionError}</span>{/if}
          </div>
        </div>
      {/if}
    </section>

    <!-- Shader -->
    <section class="flex min-h-0 flex-col gap-3 overflow-y-auto [&>*]:shrink-0">
      <ShaderCanvas source={canvasSource} width={params.width ?? 640} height={params.height ?? 360} />

      <div class="flex flex-wrap items-center gap-2 text-xs text-muted-foreground">
        <label for="shader-version">Version</label>
        <select
          id="shader-version"
          class="rounded border border-input bg-background px-2 py-1"
          value={pinnedShaderId ?? ""}
          onchange={(e) => {
            pinnedShaderId = e.currentTarget.value ? Number(e.currentTarget.value) : null;
            editorText = editorBase;
          }}
        >
          <option value="">Latest that compiles</option>
          {#each shaders as s, i}
            <option value={s.id}>#{i + 1} by {s.author}{s.compiled ? "" : " (does not compile)"}</option>
          {/each}
        </select>
        {#if dirty}
          <span class="text-amber-300">Edited</span>
          <button class="rounded bg-muted px-2 py-0.5 hover:bg-muted/70" onclick={revert}>Discard edits</button>
        {/if}
        {#if shownShader && !shownShader.compiled}
          <span class="text-red-300">This version does not compile on the renderer.</span>
        {/if}
      </div>

      <div class="flex flex-wrap items-center gap-2 text-xs text-muted-foreground">
        <label for="video-seconds">Export video</label>
        <input
          id="video-seconds"
          type="number"
          min="1"
          max="120"
          step="1"
          bind:value={videoSeconds}
          class="w-16 rounded border border-input bg-background px-2 py-1 tabular-nums"
        />
        <span>seconds at</span>
        <select bind:value={videoSize} aria-label="Video size" class="rounded border border-input bg-background px-2 py-1">
          <option value="640x360">640 × 360</option>
          <option value="1280x720">1280 × 720</option>
          <option value="1920x1080">1920 × 1080</option>
        </select>
        <button
          class="rounded bg-muted px-2 py-1 hover:bg-muted/70 disabled:opacity-50"
          disabled={videoBusy || !canvasSource}
          onclick={exportVideo}
        >
          {videoBusy ? "Rendering…" : "Download MP4"}
        </button>
        {#if videoError}<span class="whitespace-pre-wrap text-red-300">{videoError}</span>{/if}
      </div>

      <textarea
        bind:value={editorText}
        oninput={onEdit}
        spellcheck="false"
        readonly={!interactive || busy}
        placeholder="No shader yet."
        class="h-72 resize-y rounded-lg border border-border bg-card p-3 font-mono text-xs leading-relaxed outline-none focus:border-ring"
      ></textarea>
      {#if shownShader?.compile_log}
        <pre class="rounded bg-red-500/10 p-2 font-mono text-xs whitespace-pre-wrap text-red-200">{shownShader.compile_log}</pre>
      {/if}

      <dl class="grid grid-cols-2 gap-x-4 gap-y-1 rounded-lg border border-border bg-card p-3 text-xs sm:grid-cols-4">
        <div><dt class="text-muted-foreground">Working time</dt><dd class="tabular-nums">{duration(session.active_ms) || "0 s"}</dd></div>
        <div><dt class="text-muted-foreground">Requests</dt><dd class="tabular-nums">{session.requests}</dd></div>
        <div><dt class="text-muted-foreground">Generation speed</dt><dd class="tabular-nums">{session.gen_tps ? `${session.gen_tps.toFixed(1)} tok/s` : "n/a"}</dd></div>
        <div><dt class="text-muted-foreground">Tokens out</dt><dd class="tabular-nums">{count(session.completion_tokens)}</dd></div>
        <div><dt class="text-muted-foreground">Shader versions</dt><dd class="tabular-nums">{session.shaders}</dd></div>
        <div><dt class="text-muted-foreground">Compile failures</dt><dd class="tabular-nums">{session.compile_failures}</dd></div>
        {#if editToolOf(session)}
          <div><dt class="text-muted-foreground">Edits (did not apply)</dt><dd class="tabular-nums">{session.edits} ({session.edit_failures})</dd></div>
        {/if}
        <div><dt class="text-muted-foreground">Screenshots</dt><dd class="tabular-nums">{session.screenshots}</dd></div>
        <div><dt class="text-muted-foreground">Largest prompt</dt><dd class="tabular-nums">{count(Math.max(0, ...detail.requests.map((r: any) => r.prompt_tokens ?? 0)))} tok</dd></div>
      </dl>

      <details class="rounded-lg border border-border bg-card p-3 text-xs">
        <summary class="cursor-pointer select-none">Requests ({detail.requests.length})</summary>
        <div class="mt-2 overflow-x-auto">
          <table class="w-full text-right tabular-nums">
            <thead class="text-muted-foreground">
              <tr>
                <th class="text-left font-normal">#</th>
                <th class="font-normal">Wall</th>
                <th class="font-normal">First token</th>
                <th class="font-normal">Prompt tok</th>
                <th class="font-normal">Cached</th>
                <th class="font-normal">Out tok</th>
                <th class="font-normal">Out tok/s</th>
                <th class="font-normal">Tools</th>
              </tr>
            </thead>
            <tbody>
              {#each detail.requests as r, i}
                <tr class="border-t border-border">
                  <td class="text-left">{i + 1}</td>
                  <td>{duration(r.wall_ms)}</td>
                  <td>{r.first_token_ms != null ? `${r.first_token_ms} ms` : ""}</td>
                  <td>{count(r.prompt_tokens)}</td>
                  <td>{count(r.cached_tokens)}</td>
                  <td>{count(r.completion_tokens)}</td>
                  <td>{r.gen_tps ? r.gen_tps.toFixed(1) : ""}</td>
                  <td>{r.error ? "error" : r.tool_calls}</td>
                </tr>
              {/each}
            </tbody>
          </table>
        </div>
      </details>

      <div class="rounded-lg border border-border bg-card p-3 text-xs">
        <div class="flex flex-wrap items-center gap-2">
          <label for="session-title" class="text-muted-foreground">Title</label>
          <input id="session-title" bind:value={title} class="min-w-0 flex-1 rounded border border-input bg-background px-2 py-1" />
          <span class="text-muted-foreground">Rating</span>
          {#each [1, 2, 3, 4, 5] as n}
            <button
              class="size-6 rounded {rating === n ? 'bg-primary text-primary-foreground' : 'bg-muted hover:bg-muted/70'}"
              aria-pressed={rating === n}
              onclick={() => (rating = rating === n ? null : n)}
            >
              {n}
            </button>
          {/each}
        </div>
        <textarea
          bind:value={notes}
          rows="2"
          placeholder="Notes on the result"
          class="mt-2 w-full resize-y rounded border border-input bg-background p-2"
        ></textarea>
        <button class="mt-1 rounded bg-muted px-3 py-1 hover:bg-muted/70" onclick={saveReview}>
          {reviewSaved ? "Saved" : "Save"}
        </button>
      </div>
    </section>
  </div>
{/if}

<script lang="ts">
  import { onDestroy, onMount } from "svelte";
  import EndpointPicker from "$lib/bench/EndpointPicker.svelte";
  import ImageAttach from "$lib/bench/ImageAttach.svelte";
  import { api, effortOf, EFFORTS, editToolOf, parseJson, count, duration, quantOf, STATUS_LABEL, statusClass } from "$lib/bench/api";

  let runs = $state<any[]>([]);
  let prompts = $state<any[]>([]);
  let defaults = $state<any>(null);
  let error = $state("");
  let notice = $state("");

  let endpointId = $state<number | null>(null);
  let model = $state<string | null>(null);
  let promptChoice = $state<number | "new">("new");
  let promptName = $state("");
  let promptBody = $state("");
  let promptImages = $state<number[]>([]);
  let runCount = $state(3);
  let maxSteps = $state(40);
  let timeoutMin = $state(30);
  let editTool = $state(false);
  let effort = $state("");
  let starting = $state(false);

  let timer: ReturnType<typeof setInterval>;

  async function loadRuns() {
    runs = await api("/sessions?kind=benchmark");
  }

  onMount(async () => {
    try {
      [prompts, defaults] = await Promise.all([api("/prompts"), api("/defaults")]);
      await loadRuns();
      maxSteps = defaults.params.max_steps;
      timeoutMin = Math.round(defaults.params.timeout_secs / 60);
      if (prompts.length) choosePrompt(prompts[0].id);
    } catch (e) {
      error = String((e as Error).message);
    }
    // Runs change on their own while the model works.
    timer = setInterval(() => {
      if (runs.some((r) => r.status === "running" || r.status === "queued")) loadRuns().catch(() => {});
    }, 2000);
  });
  onDestroy(() => clearInterval(timer));

  function choosePrompt(value: number | "new") {
    promptChoice = value;
    const p = prompts.find((x) => x.id === value);
    promptName = p?.name ?? "";
    promptBody = p?.body ?? "";
    promptImages = parseJson(p?.images) ?? [];
  }

  async function start() {
    error = notice = "";
    if (endpointId == null) return void (error = "Add a model server first.");
    if (!promptName.trim() || !promptBody.trim()) return void (error = "The prompt needs a name and some text.");
    starting = true;
    try {
      // Saving returns the existing row when nothing changed, so a prompt
      // edited here becomes a new version and old runs keep theirs.
      const prompt = await api("/prompts", { name: promptName, body: promptBody, images: promptImages });
      prompts = await api("/prompts");
      promptChoice = prompt.id;
      const { ids } = await api("/sessions", {
        kind: "benchmark",
        endpoint_id: endpointId,
        model: model ?? undefined,
        prompt_id: prompt.id,
        count: runCount,
        params: { ...defaults.params, max_steps: maxSteps, timeout_secs: timeoutMin * 60, edit_tool: editTool, reasoning_effort: effort || null },
      });
      notice = `Queued ${ids.length} run${ids.length === 1 ? "" : "s"}. They run one at a time.`;
      await loadRuns();
    } catch (e) {
      error = String((e as Error).message);
    } finally {
      starting = false;
    }
  }

  async function remove(id: number) {
    try {
      await api(`/sessions/${id}`, undefined, "DELETE");
      await loadRuns();
    } catch (e) {
      error = String((e as Error).message);
    }
  }

  async function stop(id: number) {
    await api(`/sessions/${id}/stop`, {});
    await loadRuns();
  }

  const mean = (xs: number[]) => (xs.length ? xs.reduce((a, b) => a + b, 0) / xs.length : null);

  // Finished runs grouped by what was compared: the prompt version, the
  // model label and the quant the server reported.
  const groups = $derived.by(() => {
    const map = new Map<string, any>();
    for (const r of runs) {
      if (r.status === "running" || r.status === "queued") continue;
      const quant = quantOf(r);
      const editTool = editToolOf(r);
      const effort = effortOf(r);
      const key = `${r.prompt_id}|${r.base_url}|${r.model}|${quant}|${r.vision}|${editTool}|${effort}`;
      if (!map.has(key)) map.set(key, { key, prompt: r.prompt_name, promptId: r.prompt_id, model: r.model, vision: r.vision, quant, editTool, effort, runs: [] });
      map.get(key).runs.push(r);
    }
    return [...map.values()].map((g) => {
      const rs: any[] = g.runs;
      const rated = rs.filter((r) => r.rating != null).map((r) => r.rating);
      return {
        ...g,
        n: rs.length,
        done: rs.filter((r) => r.status === "done").length,
        time: mean(rs.map((r) => r.active_ms)),
        tps: mean(rs.filter((r) => r.gen_tps).map((r) => r.gen_tps)),
        requests: mean(rs.map((r) => r.requests)),
        tokens: mean(rs.map((r) => r.completion_tokens)),
        failures: mean(rs.map((r) => r.compile_failures)),
        edits: mean(rs.map((r) => r.edits)),
        editFailures: mean(rs.map((r) => r.edit_failures)),
        rating: mean(rated),
        rated: rated.length,
      };
    });
  });
</script>

<div class="h-full space-y-6 overflow-y-auto p-4">
  <section class="max-w-4xl space-y-3 rounded-lg border border-border bg-card p-4">
    <h2 class="text-sm font-semibold">New benchmark run</h2>
    <p class="text-xs text-muted-foreground">
      The model gets this one prompt and works alone, taking screenshots of its shader, until it calls done.
    </p>
    <EndpointPicker bind:value={endpointId} bind:model />

    <div class="flex flex-wrap items-center gap-2 text-sm">
      <label for="prompt" class="text-muted-foreground">Prompt</label>
      <select
        id="prompt"
        class="min-w-48 rounded border border-input bg-background px-2 py-1"
        value={promptChoice}
        onchange={(e) => choosePrompt(e.currentTarget.value === "new" ? "new" : Number(e.currentTarget.value))}
      >
        {#each prompts as p}
          <option value={p.id}>{p.name} (v{p.id})</option>
        {/each}
        <option value="new">New prompt…</option>
      </select>
      <input
        bind:value={promptName}
        placeholder="Prompt name"
        aria-label="Prompt name"
        class="min-w-40 flex-1 rounded border border-input bg-background px-2 py-1"
      />
    </div>
    <textarea
      bind:value={promptBody}
      rows="5"
      placeholder="Describe the shader to write. Changing the text or the images saves a new version when you start."
      aria-label="Prompt text"
      class="w-full resize-y rounded border border-input bg-background p-2 text-sm"
    ></textarea>
    <ImageAttach bind:ids={promptImages} />

    <div class="flex flex-wrap items-end gap-3 text-sm">
      <label class="space-y-1">
        <span class="block text-xs text-muted-foreground">Runs</span>
        <input type="number" min="1" max="50" bind:value={runCount} class="w-20 rounded border border-input bg-background px-2 py-1" />
      </label>
      <label class="space-y-1">
        <span class="block text-xs text-muted-foreground">Step limit</span>
        <input type="number" min="1" max="500" bind:value={maxSteps} class="w-20 rounded border border-input bg-background px-2 py-1" />
      </label>
      <label class="space-y-1">
        <span class="block text-xs text-muted-foreground">Time limit (minutes)</span>
        <input type="number" min="1" max="600" bind:value={timeoutMin} class="w-24 rounded border border-input bg-background px-2 py-1" />
      </label>
      <label class="space-y-1" title="Sent to the server as reasoning_effort. Leave on the server's default unless the API asks for a value.">
        <span class="block text-xs text-muted-foreground">Reasoning effort</span>
        <select bind:value={effort} class="rounded border border-input bg-background px-2 py-1">
          <option value="">Server default</option>
          {#each EFFORTS as e}<option value={e}>{e}</option>{/each}
        </select>
      </label>
      <label class="flex items-center gap-2 pb-1.5 text-xs" title="Adds edit_shader, which replaces pieces of the shader's text, so a small change does not need the whole source written again.">
        <input type="checkbox" bind:checked={editTool} />
        <span>Offer the edit tool</span>
      </label>
      <button
        class="rounded bg-primary px-4 py-1.5 font-medium text-primary-foreground disabled:opacity-50"
        disabled={starting}
        onclick={start}
      >
        Start
      </button>
      {#if error}<span class="text-xs text-red-300">{error}</span>{/if}
      {#if notice}<span class="text-xs text-muted-foreground">{notice}</span>{/if}
    </div>
  </section>

  {#if groups.length}
    <section class="space-y-2">
      <h2 class="text-sm font-semibold">Comparison</h2>
      <p class="text-xs text-muted-foreground">Averages over finished runs of the same prompt version on the same model and quant, as the server reported them.</p>
      <div class="overflow-x-auto rounded-lg border border-border">
        <table class="w-full text-right text-sm tabular-nums">
          <thead class="bg-card text-xs text-muted-foreground">
            <tr>
              <th class="px-3 py-2 text-left font-normal">Prompt</th>
              <th class="px-3 py-2 text-left font-normal">Model</th>
              <th class="px-3 py-2 text-left font-normal">Quant</th>
              <th class="px-3 py-2 text-left font-normal">Edit tool</th>
              <th class="px-3 py-2 font-normal">Runs</th>
              <th class="px-3 py-2 font-normal">Called done</th>
              <th class="px-3 py-2 font-normal">Time</th>
              <th class="px-3 py-2 font-normal">Tok/s</th>
              <th class="px-3 py-2 font-normal">Requests</th>
              <th class="px-3 py-2 font-normal">Tokens out</th>
              <th class="px-3 py-2 font-normal">Compile failures</th>
              <th class="px-3 py-2 font-normal">Rating</th>
            </tr>
          </thead>
          <tbody>
            {#each groups as g (g.key)}
              <tr class="border-t border-border">
                <td class="px-3 py-2 text-left">{g.prompt} <span class="text-muted-foreground">v{g.promptId}</span></td>
                <td class="px-3 py-2 text-left">{g.model}{g.vision ? "" : " (text only)"}{g.effort ? ` · effort ${g.effort}` : ""}</td>
                <td class="px-3 py-2 text-left">{g.quant || "not reported"}</td>
                <td class="px-3 py-2 text-left" title="Average edits per run, and how many did not apply">
                  {g.editTool ? `on · ${g.edits.toFixed(1)} edits, ${g.editFailures.toFixed(1)} failed` : "off"}
                </td>
                <td class="px-3 py-2">{g.n}</td>
                <td class="px-3 py-2">{g.done} of {g.n}</td>
                <td class="px-3 py-2">{duration(g.time)}</td>
                <td class="px-3 py-2">{g.tps ? g.tps.toFixed(1) : "n/a"}</td>
                <td class="px-3 py-2">{g.requests?.toFixed(1)}</td>
                <td class="px-3 py-2">{count(Math.round(g.tokens ?? 0))}</td>
                <td class="px-3 py-2">{g.failures?.toFixed(1)}</td>
                <td class="px-3 py-2">{g.rating != null ? `${g.rating.toFixed(1)} (${g.rated} rated)` : "not rated"}</td>
              </tr>
            {/each}
          </tbody>
        </table>
      </div>
    </section>
  {/if}

  <section class="space-y-2">
    <h2 class="text-sm font-semibold">Runs</h2>
    {#if !runs.length}
      <p class="text-sm text-muted-foreground">No runs yet.</p>
    {:else}
      <div class="overflow-x-auto rounded-lg border border-border">
        <table class="w-full text-right text-sm tabular-nums">
          <thead class="bg-card text-xs text-muted-foreground">
            <tr>
              <th class="px-3 py-2 text-left font-normal">Result</th>
              <th class="px-3 py-2 text-left font-normal">Run</th>
              <th class="px-3 py-2 text-left font-normal">Model</th>
              <th class="px-3 py-2 text-left font-normal">Status</th>
              <th class="px-3 py-2 font-normal">Time</th>
              <th class="px-3 py-2 font-normal">Tok/s</th>
              <th class="px-3 py-2 font-normal">Requests</th>
              <th class="px-3 py-2 font-normal">Tokens out</th>
              <th class="px-3 py-2 font-normal">Compile failures</th>
              <th class="px-3 py-2 font-normal">Screenshots</th>
              <th class="px-3 py-2 font-normal">Rating</th>
              <th class="px-3 py-2"></th>
            </tr>
          </thead>
          <tbody>
            {#each runs as r (r.id)}
              <tr class="border-t border-border hover:bg-muted/30">
                <td class="px-3 py-2 text-left">
                  <a href="/run?id={r.id}" aria-label="Open run {r.id}">
                    {#if r.last_screenshot_id}
                      <img
                        src="/api/bench/screenshots/{r.last_screenshot_id}.png"
                        alt="Last screenshot of run {r.id}"
                        class="h-12 w-[5.33rem] rounded border border-border object-cover"
                        loading="lazy"
                      />
                    {:else}
                      <div class="grid h-12 w-[5.33rem] place-items-center rounded border border-border text-xs text-muted-foreground">none</div>
                    {/if}
                  </a>
                </td>
                <td class="px-3 py-2 text-left">
                  <a href="/run?id={r.id}" class="hover:underline">#{r.id} {r.title}</a>
                  <div class="text-xs text-muted-foreground">{r.prompt_name} v{r.prompt_id} · {r.created_at}</div>
                </td>
                <td class="px-3 py-2 text-left">
                  {r.model}
                  <div class="text-xs text-muted-foreground">{quantOf(r) || r.endpoint_name}{r.vision ? "" : " · text only"}{editToolOf(r) ? " · edit tool" : ""}{effortOf(r) ? ` · effort ${effortOf(r)}` : ""}</div>
                </td>
                <td class="px-3 py-2 text-left">
                  <span class="rounded px-2 py-0.5 text-xs font-medium whitespace-nowrap {statusClass(r.status)}" title={r.error ?? ""}>
                    {STATUS_LABEL[r.status] ?? r.status}
                  </span>
                </td>
                <td class="px-3 py-2 whitespace-nowrap">
                  {r.live ? duration(r.live.turn_ms) : duration(r.active_ms)}
                </td>
                <td class="px-3 py-2 whitespace-nowrap">
                  {#if r.live?.tps}
                    <span title="Estimated from the request in progress">~{r.live.tps.toFixed(1)}</span>
                  {:else}
                    {r.gen_tps ? r.gen_tps.toFixed(1) : ""}
                  {/if}
                </td>
                <td class="px-3 py-2">{r.requests}</td>
                <td class="px-3 py-2">{count(r.completion_tokens)}</td>
                <td class="px-3 py-2">{r.compile_failures}</td>
                <td class="px-3 py-2">{r.screenshots}</td>
                <td class="px-3 py-2">{r.rating ?? ""}</td>
                <td class="px-3 py-2 whitespace-nowrap">
                  {#if r.status === "running" || r.status === "queued"}
                    <button class="rounded px-2 py-0.5 text-xs text-red-300 hover:bg-red-500/15" onclick={() => stop(r.id)}>Stop</button>
                  {:else}
                    <button class="rounded px-2 py-0.5 text-xs text-muted-foreground hover:text-red-300" onclick={() => remove(r.id)}>Delete</button>
                  {/if}
                </td>
              </tr>
            {/each}
          </tbody>
        </table>
      </div>
    {/if}
  </section>
</div>

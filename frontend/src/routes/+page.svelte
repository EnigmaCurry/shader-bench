<script lang="ts">
  import { onMount } from "svelte";
  import EndpointPicker from "$lib/bench/EndpointPicker.svelte";
  import SessionView from "$lib/bench/SessionView.svelte";
  import { api, EFFORTS, quantOf, STATUS_LABEL } from "$lib/bench/api";

  // The workbench: develop a shader with a model, turn by turn, watching it
  // live. A prompt that works here can be saved for benchmark runs.
  let sessions = $state<any[]>([]);
  let selected = $state<number | null>(null);
  let endpointId = $state<number | null>(null);
  let model = $state<string | null>(null);
  let editTool = $state(false);
  let effort = $state("");
  let error = $state("");

  async function load() {
    sessions = await api("/sessions?kind=interactive");
  }

  function select(id: number | null) {
    selected = id;
    history.replaceState(null, "", id == null ? "/" : `/?id=${id}`);
  }

  onMount(async () => {
    try {
      await load();
      const wanted = Number(new URLSearchParams(location.search).get("id"));
      selected = sessions.some((s) => s.id === wanted) ? wanted : (sessions[0]?.id ?? null);
    } catch (e) {
      error = String((e as Error).message);
    }
  });

  async function create() {
    error = "";
    if (endpointId == null) {
      error = "Add a model server first.";
      return;
    }
    try {
      const { ids } = await api("/sessions", { kind: "interactive", endpoint_id: endpointId, model: model ?? undefined, params: { edit_tool: editTool, reasoning_effort: effort || null } });
      await load();
      select(ids[0]);
    } catch (e) {
      error = String((e as Error).message);
    }
  }

  async function remove(id: number) {
    try {
      await api(`/sessions/${id}`, undefined, "DELETE");
      await load();
      if (selected === id) select(sessions[0]?.id ?? null);
    } catch (e) {
      error = String((e as Error).message);
    }
  }
</script>

<div class="flex h-full min-h-0">
  <aside class="flex w-64 shrink-0 flex-col gap-3 overflow-y-auto border-r border-border p-3">
    <EndpointPicker bind:value={endpointId} bind:model />
    <button class="rounded bg-primary px-3 py-1.5 text-sm font-medium text-primary-foreground" onclick={create}>
      New session
    </button>
    <label class="flex items-center gap-2 text-xs text-muted-foreground" title="Adds edit_shader to new sessions, so the model can change pieces of the shader without writing all of it again.">
      <input type="checkbox" bind:checked={editTool} />
      <span>Offer the edit tool</span>
    </label>
    <label class="flex items-center gap-2 text-xs text-muted-foreground" title="Sent to the server as reasoning_effort for new sessions.">
      <span>Reasoning effort</span>
      <select bind:value={effort} class="min-w-0 flex-1 rounded border border-input bg-background px-1 py-0.5">
        <option value="">Server default</option>
        {#each EFFORTS as e}<option value={e}>{e}</option>{/each}
      </select>
    </label>
    {#if error}<p class="text-xs text-red-300">{error}</p>{/if}

    <ul class="space-y-1 text-sm">
      {#each sessions as s (s.id)}
        <li class="group flex items-center gap-1">
          <button
            class="min-w-0 flex-1 rounded px-2 py-1.5 text-left {selected === s.id ? 'bg-secondary' : 'hover:bg-muted/50'}"
            aria-current={selected === s.id}
            onclick={() => select(s.id)}
          >
            <span class="block truncate">{s.title || `Session ${s.id}`}</span>
            <span class="block truncate text-xs text-muted-foreground">
              {s.model}{quantOf(s) ? ` ${quantOf(s).split(" ")[0]}` : ""} · {s.status === "idle" ? `${s.shaders} versions` : (STATUS_LABEL[s.status] ?? s.status)}
            </span>
          </button>
          <button
            class="rounded px-1.5 py-1 text-xs text-muted-foreground opacity-0 group-hover:opacity-100 hover:text-red-300 focus:opacity-100"
            aria-label="Delete session {s.id}"
            onclick={() => remove(s.id)}
          >
            ✕
          </button>
        </li>
      {/each}
    </ul>
  </aside>

  <div class="min-h-0 min-w-0 flex-1 p-4">
    {#if selected != null}
      <SessionView id={selected} onchange={load} />
    {:else}
      <div class="grid h-full place-items-center text-center text-sm text-muted-foreground">
        <p class="max-w-md">
          Pick a model server and start a session to develop a shader with it. When you have a prompt that works in one
          message, save it under Benchmark runs and run it unattended against each model.
        </p>
      </div>
    {/if}
  </div>
</div>

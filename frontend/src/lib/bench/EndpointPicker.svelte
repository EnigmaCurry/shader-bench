<script lang="ts">
  import { onMount } from "svelte";
  import { api } from "./api";

  // Chooses a model endpoint, and adds or removes them.
  let { value = $bindable(null) }: { value?: number | null } = $props();

  let endpoints = $state<any[]>([]);
  let adding = $state(false);
  let error = $state("");
  let probe = $state("");
  let form = $state({ name: "", base_url: "", api_key: "", model: "", vision: true });

  async function load() {
    endpoints = await api("/endpoints");
    if (!endpoints.some((e) => e.id === value)) value = endpoints[0]?.id ?? null;
    if (!endpoints.length) adding = true;
  }
  onMount(() => load().catch((e) => (error = String(e.message))));

  async function add() {
    error = "";
    try {
      const created = await api("/endpoints", form);
      form = { name: "", base_url: "", api_key: "", model: "", vision: true };
      adding = false;
      await load();
      value = created.id;
    } catch (e) {
      error = String((e as Error).message);
    }
  }

  async function remove() {
    if (value == null) return;
    await api(`/endpoints/${value}`, undefined, "DELETE");
    probe = "";
    await load();
  }

  // Asks the server what it is running, to confirm the endpoint works.
  async function check() {
    if (value == null) return;
    probe = "Checking…";
    try {
      const info = await api(`/endpoints/${value}/probe`);
      const models: any[] = info?.models?.data ?? [];
      if (!info?.models) {
        probe = "No answer to GET /models: the server is unreachable or rejected the API key.";
        return;
      }
      const meta = models[0]?.meta;
      const vision = info?.props?.modalities?.vision;
      probe =
        `Reachable. Models: ${models.map((m) => m.id).join(", ") || "none listed"}` +
        (meta?.ftype ? ` · ${meta.ftype}` : "") +
        (meta?.n_ctx ? ` · ${Number(meta.n_ctx).toLocaleString("en-US")} ctx` : "") +
        (vision === undefined ? "" : vision ? " · vision on" : " · vision off");
    } catch (e) {
      probe = String((e as Error).message);
    }
  }
</script>

<div class="space-y-2 text-sm">
  <div class="flex flex-wrap items-center gap-2">
    <label for="endpoint" class="text-muted-foreground">Model</label>
    <select id="endpoint" bind:value class="min-w-48 rounded border border-input bg-background px-2 py-1">
      {#each endpoints as e}
        <option value={e.id}>{e.name}{e.vision ? "" : " (text only)"}</option>
      {/each}
    </select>
    <button class="rounded bg-muted px-2 py-1 text-xs hover:bg-muted/70" onclick={check} disabled={value == null}>Check</button>
    <button class="rounded bg-muted px-2 py-1 text-xs hover:bg-muted/70" onclick={() => (adding = !adding)}>
      {adding ? "Cancel" : "Add model"}
    </button>
    {#if value != null}
      <button class="rounded px-2 py-1 text-xs text-muted-foreground hover:text-red-300" onclick={remove}>Remove</button>
    {/if}
  </div>
  {#if probe}<p class="text-xs text-muted-foreground">{probe}</p>{/if}

  {#if adding}
    <form
      class="grid grid-cols-1 gap-2 rounded-lg border border-border bg-card p-3 sm:grid-cols-2"
      onsubmit={(e) => {
        e.preventDefault();
        add();
      }}
    >
      <label class="space-y-1">
        <span class="text-xs text-muted-foreground">Label (say which quant)</span>
        <input bind:value={form.name} required placeholder="qwen4 UD-IQ4_XS" class="w-full rounded border border-input bg-background px-2 py-1" />
      </label>
      <label class="space-y-1">
        <span class="text-xs text-muted-foreground">Model id</span>
        <input bind:value={form.model} required placeholder="qwen4-35b-a3b" class="w-full rounded border border-input bg-background px-2 py-1" />
      </label>
      <label class="space-y-1">
        <span class="text-xs text-muted-foreground">Base URL, ending in /v1</span>
        <input bind:value={form.base_url} required placeholder="http://127.0.0.1:8080/v1" class="w-full rounded border border-input bg-background px-2 py-1" />
      </label>
      <label class="space-y-1">
        <span class="text-xs text-muted-foreground">API key (optional)</span>
        <input bind:value={form.api_key} type="password" autocomplete="off" class="w-full rounded border border-input bg-background px-2 py-1" />
      </label>
      <label class="flex items-center gap-2 text-xs sm:col-span-2">
        <input type="checkbox" bind:checked={form.vision} />
        Send screenshots as images (the model must accept image input)
      </label>
      <div class="flex items-center gap-2 sm:col-span-2">
        <button class="rounded bg-primary px-3 py-1 text-sm font-medium text-primary-foreground">Add</button>
        {#if error}<span class="text-xs text-red-300">{error}</span>{/if}
      </div>
    </form>
  {:else if error}
    <p class="text-xs text-red-300">{error}</p>
  {/if}
</div>

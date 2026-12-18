<script lang="ts">
  import { onMount } from "svelte";
  import { api } from "./api";

  // Chooses a model server. What it is running (model, quant, context,
  // vision) is read from the server, not typed in.
  let {
    value = $bindable(null),
    model = $bindable(null),
  }: { value?: number | null; model?: string | null } = $props();

  let endpoints = $state<any[]>([]);
  let adding = $state(false);
  let error = $state("");
  const blank = () => ({ name: "", base_url: "", api_key: "", model: "", vision: true, api: "chat", clear_api_key: false });
  let form = $state(blank());
  // The saved server the form is changing, or null while adding one.
  let editing = $state<number | null>(null);
  const edited = $derived(endpoints.find((e) => e.id === editing));
  // The models the server being added offers, once asked.
  let offered = $state<string[] | null>(null);
  let listing = $state(false);
  let listError = $state("");

  async function listModels() {
    listError = "";
    if (!form.base_url.trim()) return void (listError = "Enter the base URL first.");
    listing = true;
    try {
      // While editing, an empty key field means the stored key.
      const info = await api("/probe", {
        base_url: form.base_url,
        api_key: form.api_key,
        endpoint_id: form.clear_api_key ? null : editing,
      });
      if (!info?.models) {
        offered = null;
        listError = "No answer: the server is unreachable, the URL is wrong, or it rejected the API key.";
        return;
      }
      offered = (info.models.data ?? []).map((m: any) => String(m.id)).sort((a: string, b: string) => a.localeCompare(b));
      if (offered!.length === 1) form.model = offered![0];
      else if (!offered!.length) listError = "The server lists no models; type the model id.";
    } catch (e) {
      listError = String((e as Error).message);
    } finally {
      listing = false;
    }
  }

  // What the selected server reported.
  let detected = $state<{ state: "checking" | "ok" | "down"; models: any[]; vision?: boolean } | null>(null);

  const current = $derived(endpoints.find((e) => e.id === value));
  const chosen = $derived(detected?.models.find((m) => m.id === model) ?? detected?.models[0]);

  async function load() {
    endpoints = await api("/endpoints");
    if (!endpoints.some((e) => e.id === value)) value = endpoints[0]?.id ?? null;
    if (!endpoints.length) adding = true;
  }
  onMount(() => load().catch((e) => (error = String(e.message))));

  async function detect(id: number) {
    detected = { state: "checking", models: [] };
    try {
      const info = await api(`/endpoints/${id}/probe`);
      if (id !== value) return; // the selection moved on while waiting
      const models: any[] = info?.models?.data ?? [];
      if (!info?.models) {
        detected = { state: "down", models: [] };
        // Fall back to the model saved with the server, if there is one.
        model = endpoints.find((e) => e.id === id)?.model || null;
        return;
      }
      detected = { state: "ok", models, vision: info?.props?.modalities?.vision };
      const stored = endpoints.find((e) => e.id === id)?.model;
      // One model: that is the one. Several: keep a valid choice, else the
      // server entry's default, else the first.
      if (!models.some((m) => m.id === model)) {
        model = models.find((m) => m.id === stored)?.id ?? models[0]?.id ?? null;
      }
    } catch {
      detected = { state: "down", models: [] };
    }
  }

  // Ask the server again whenever a different one is selected.
  $effect(() => {
    if (value != null) detect(value);
    else detected = null;
  });

  function closeForm() {
    form = blank();
    offered = null;
    listError = error = "";
    adding = false;
    editing = null;
  }

  function startAdd() {
    closeForm();
    adding = true;
  }

  function startEdit() {
    if (!current) return;
    closeForm();
    form = { ...blank(), name: current.name, base_url: current.base_url, model: current.model ?? "", vision: !!current.vision, api: current.api ?? "chat" };
    editing = current.id;
    adding = true;
  }

  async function save() {
    error = "";
    try {
      if (editing != null) {
        const id = editing;
        // Notes are not in the form; send them back unchanged.
        await api(`/endpoints/${id}`, { ...form, notes: edited?.notes ?? "" });
        closeForm();
        await load();
        // Same server selected, so ask again by hand, and let its stored
        // model replace the earlier choice.
        if (value === id) {
          model = null;
          detect(id);
        }
      } else {
        const created = await api("/endpoints", form);
        closeForm();
        await load();
        value = created.id;
      }
    } catch (e) {
      error = String((e as Error).message);
    }
  }

  async function remove() {
    if (value == null) return;
    await api(`/endpoints/${value}`, undefined, "DELETE");
    await load();
  }

  function describe(m: any): string {
    const parts = [m?.id];
    if (m?.meta?.ftype) parts.push(m.meta.ftype);
    if (m?.meta?.n_ctx) parts.push(`${Number(m.meta.n_ctx).toLocaleString("en-US")} ctx`);
    return parts.filter(Boolean).join(" · ");
  }
</script>

<div class="space-y-2 text-sm">
  <div class="flex flex-wrap items-center gap-2">
    <label for="endpoint" class="text-muted-foreground">Server</label>
    <select id="endpoint" bind:value class="min-w-40 rounded border border-input bg-background px-2 py-1">
      {#each endpoints as e}
        <option value={e.id}>{e.name}</option>
      {/each}
    </select>
    {#if value != null}
      <button class="rounded bg-muted px-2 py-1 text-xs hover:bg-muted/70" onclick={() => detect(value!)}>Refresh</button>
    {/if}
    {#if adding}
      <button class="rounded bg-muted px-2 py-1 text-xs hover:bg-muted/70" onclick={closeForm}>Cancel</button>
    {:else}
      {#if value != null}
        <button class="rounded bg-muted px-2 py-1 text-xs hover:bg-muted/70" onclick={startEdit}>Edit</button>
      {/if}
      <button class="rounded bg-muted px-2 py-1 text-xs hover:bg-muted/70" onclick={startAdd}>Add server</button>
    {/if}
    {#if value != null && !adding}
      <button class="rounded px-2 py-1 text-xs text-muted-foreground hover:text-red-300" onclick={remove}>Remove</button>
    {/if}
  </div>

  {#if detected?.state === "checking"}
    <p class="text-xs text-muted-foreground">Asking the server what it is running…</p>
  {:else if detected?.state === "down"}
    {#if current?.model}
      <p class="text-xs text-amber-300">
        {current.base_url} did not list its models (some APIs do not, or it is unreachable). Runs will ask for
        <span class="text-foreground">{current.model}</span>.
      </p>
    {:else}
      <p class="text-xs text-red-300">
        No answer from {current?.base_url}: it is unreachable or rejected the API key.
      </p>
    {/if}
  {:else if detected?.state === "ok"}
    {#if detected.models.length > 1}
      <div class="flex flex-wrap items-center gap-2">
        <label for="model" class="text-muted-foreground">Model</label>
        <select id="model" bind:value={model} class="min-w-40 rounded border border-input bg-background px-2 py-1">
          {#each detected.models as m}
            <option value={m.id}>{m.id}</option>
          {/each}
        </select>
      </div>
    {/if}
    <p class="text-xs text-muted-foreground">
      <span class="text-foreground">Running: {chosen ? describe(chosen) : "no models listed"}</span>
      {#if current?.api === "responses"}· Responses API{/if}
      {#if detected.vision === true}
        · sees screenshots
      {:else if detected.vision === false}
        · text only (vision is off on the server)
      {:else}
        · {current?.vision ? "screenshots sent as images" : "text only"} (as set for this server)
      {/if}
    </p>
  {/if}

  {#if adding}
    <form
      class="grid grid-cols-1 gap-2 rounded-lg border border-border bg-card p-3"
      onsubmit={(e) => {
        e.preventDefault();
        save();
      }}
    >
      {#if edited}
        <p class="text-xs text-muted-foreground">
          Editing <span class="text-foreground">{edited.name}</span>. Sessions already run keep the details they ran with.
        </p>
      {/if}
      <label class="space-y-1">
        <span class="text-xs text-muted-foreground">Name for this server</span>
        <input bind:value={form.name} required placeholder="workstation llama.cpp" class="w-full rounded border border-input bg-background px-2 py-1" />
      </label>
      <label class="space-y-1">
        <span class="text-xs text-muted-foreground">Base URL, ending in /v1</span>
        <input bind:value={form.base_url} required placeholder="http://127.0.0.1:8080/v1" class="w-full rounded border border-input bg-background px-2 py-1" />
      </label>
      <label class="space-y-1">
        <span class="text-xs text-muted-foreground">
          {#if edited?.has_api_key}API key. One is stored; leave empty to keep it.{:else}API key (optional){/if}
        </span>
        <input
          bind:value={form.api_key}
          type="password"
          autocomplete="off"
          disabled={form.clear_api_key}
          placeholder={edited?.has_api_key && !form.clear_api_key ? "stored key kept" : ""}
          class="w-full rounded border border-input bg-background px-2 py-1 disabled:opacity-50"
        />
      </label>
      {#if edited?.has_api_key}
        <label class="flex items-center gap-2 text-xs">
          <input type="checkbox" bind:checked={form.clear_api_key} onchange={() => form.clear_api_key && (form.api_key = "")} />
          <span>Remove the stored key</span>
        </label>
      {/if}
      <div class="space-y-1">
        <label for="new-model" class="text-xs text-muted-foreground">
          Model. Leave empty for a server that runs one model (llama.cpp); choose one for a gateway or cloud API.
        </label>
        <div class="flex gap-2">
          <input
            id="new-model"
            bind:value={form.model}
            list="offered-models"
            autocomplete="off"
            placeholder={offered?.length ? `Pick from ${offered.length} models, or type to filter` : "Model id"}
            class="min-w-0 flex-1 rounded border border-input bg-background px-2 py-1"
          />
          <button type="button" class="shrink-0 rounded bg-muted px-2 py-1 text-xs hover:bg-muted/70 disabled:opacity-50" disabled={listing} onclick={listModels}>
            {listing ? "Asking…" : "List models"}
          </button>
        </div>
        <datalist id="offered-models">
          {#each offered ?? [] as id}
            <option value={id}></option>
          {/each}
        </datalist>
        {#if listError}<p class="text-xs text-red-300">{listError}</p>{/if}
      </div>
      <label class="space-y-1">
        <span class="text-xs text-muted-foreground">API</span>
        <select bind:value={form.api} class="w-full rounded border border-input bg-background px-2 py-1">
          <option value="chat">Chat completions (llama.cpp, gateways, most servers)</option>
          <option value="responses">Responses (OpenAI reasoning models with tools)</option>
        </select>
      </label>
      <label class="flex items-start gap-2 text-xs">
        <input type="checkbox" bind:checked={form.vision} class="mt-0.5" />
        <span>Send screenshots as images. Only used when the server cannot say whether it accepts images; llama.cpp reports it.</span>
      </label>
      <div class="flex items-center gap-2">
        <button class="rounded bg-primary px-3 py-1 text-sm font-medium text-primary-foreground">{editing != null ? "Save" : "Add"}</button>
        {#if error}<span class="text-xs text-red-300">{error}</span>{/if}
      </div>
    </form>
  {:else if error}
    <p class="text-xs text-red-300">{error}</p>
  {/if}
</div>

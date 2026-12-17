<script lang="ts">
  import { onMount } from "svelte";
  import SessionView from "$lib/bench/SessionView.svelte";

  // One benchmark run. The id is in the query string because the app is a
  // static build and cannot have a page per run.
  let id = $state<number | null>(null);
  let missing = $state(false);

  onMount(() => {
    const wanted = Number(new URLSearchParams(location.search).get("id"));
    if (Number.isInteger(wanted) && wanted > 0) id = wanted;
    else missing = true;
  });
</script>

<div class="flex h-full min-h-0 flex-col p-4">
  <a href="/runs" class="mb-2 text-xs text-muted-foreground hover:text-foreground">← All runs</a>
  <div class="min-h-0 flex-1">
    {#if id != null}
      <SessionView {id} />
    {:else if missing}
      <p class="text-sm text-muted-foreground">No run selected.</p>
    {/if}
  </div>
</div>

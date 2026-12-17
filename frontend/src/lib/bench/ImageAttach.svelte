<script lang="ts">
  import { api } from "./api";

  // Reference images for a prompt or a message: thumbnails, a button to
  // add more, and `addFiles` for images pasted or dropped elsewhere.
  let { ids = $bindable([]), max = 4 }: { ids?: number[]; max?: number } = $props();

  let input: HTMLInputElement;
  let busy = $state(false);
  let error = $state("");

  // Longest side sent to the model. Vision models scale images down
  // anyway, and a larger one only costs upload time and context.
  const LONGEST = 1024;

  async function shrink(file: File): Promise<string> {
    const bitmap = await createImageBitmap(file);
    const scale = Math.min(1, LONGEST / Math.max(bitmap.width, bitmap.height));
    const canvas = document.createElement("canvas");
    canvas.width = Math.max(1, Math.round(bitmap.width * scale));
    canvas.height = Math.max(1, Math.round(bitmap.height * scale));
    canvas.getContext("2d")!.drawImage(bitmap, 0, 0, canvas.width, canvas.height);
    bitmap.close();
    // PNG keeps flat art and transparency exact; photos are far smaller as JPEG.
    return file.type === "image/png" ? canvas.toDataURL("image/png") : canvas.toDataURL("image/jpeg", 0.9);
  }

  export async function addFiles(files: Iterable<File>) {
    error = "";
    const images = [...files].filter((f) => f.type.startsWith("image/"));
    if (!images.length) return;
    busy = true;
    try {
      for (const file of images) {
        if (ids.length >= max) {
          error = `At most ${max} images.`;
          break;
        }
        const { id } = await api("/images", { data_url: await shrink(file) });
        ids = [...ids, id];
      }
    } catch (e) {
      error = `Could not add the image: ${(e as Error).message}`;
    } finally {
      busy = false;
      if (input) input.value = "";
    }
  }
</script>

<div class="flex flex-wrap items-center gap-2 text-xs text-muted-foreground">
  {#each ids as id (id)}
    <div class="relative">
      <a href="/api/bench/images/{id}" target="_blank" rel="noreferrer">
        <img src="/api/bench/images/{id}" alt="Reference" class="h-14 w-auto rounded border border-border" />
      </a>
      <button
        type="button"
        class="absolute -top-1.5 -right-1.5 h-4 w-4 rounded-full bg-background text-[10px] leading-none text-foreground ring-1 ring-border hover:bg-red-500/40"
        aria-label="Remove image"
        onclick={() => (ids = ids.filter((x) => x !== id))}
      >
        ×
      </button>
    </div>
  {/each}
  <input
    bind:this={input}
    type="file"
    accept="image/png,image/jpeg,image/webp"
    multiple
    class="hidden"
    onchange={(e) => addFiles(e.currentTarget.files ?? [])}
  />
  {#if ids.length < max}
    <button type="button" class="rounded bg-muted px-2 py-1 hover:bg-muted/70 disabled:opacity-50" disabled={busy} onclick={() => input.click()}>
      {busy ? "Adding…" : ids.length ? "Add image" : "Attach reference image"}
    </button>
  {/if}
  {#if error}<span class="text-red-300">{error}</span>{/if}
</div>

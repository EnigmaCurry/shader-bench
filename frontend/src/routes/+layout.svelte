<script>
  import "./layout.css";
  import favicon from "$lib/assets/favicon.svg";
  import { page } from "$app/state";
  let { children } = $props();

  const links = [
    { href: "/", label: "Workbench" },
    { href: "/runs", label: "Benchmark runs" },
  ];
  const current = $derived(page.url.pathname.replace(/\/$/, "") || "/");
</script>

<svelte:head>
  <link rel="icon" href={favicon} />
  <title>shader-bench</title>
</svelte:head>

<div class="flex h-screen flex-col">
  <nav class="flex items-center gap-1 border-b border-border px-4 py-2 text-sm">
    <span class="mr-4 font-semibold">shader-bench</span>
    {#each links as link}
      <a
        href={link.href}
        class="rounded px-3 py-1 {current === link.href || (link.href === '/runs' && current === '/run')
          ? 'bg-secondary text-foreground'
          : 'text-muted-foreground hover:text-foreground'}"
        aria-current={current === link.href ? "page" : undefined}
      >
        {link.label}
      </a>
    {/each}
  </nav>
  <main class="min-h-0 flex-1">
    {@render children()}
  </main>
</div>

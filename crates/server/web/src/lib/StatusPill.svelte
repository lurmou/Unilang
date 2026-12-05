<script lang="ts">
  import { MOD_STATUS, type ModStatus } from './types';
  import { modStatusLabel } from './i18n.svelte';
  let { status }: { status: ModStatus } = $props();
  const s = $derived(MOD_STATUS[status] ?? { label: status, cls: 'new' });
  const label = $derived(modStatusLabel(status));
</script>

<span class="pill {s.cls}">{label}</span>

<style>
  .new { background: var(--panel2); color: var(--muted); }
  .prog { background: var(--accent-bg); color: var(--accent); }
  .rev { background: var(--info-bg); color: var(--info); }
  .upd { background: var(--warn-bg); color: var(--warn); }
  .pub { background: var(--ok-bg); color: var(--ok); }
  .del { background: var(--danger-bg); color: var(--danger); }
</style>

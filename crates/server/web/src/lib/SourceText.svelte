<script lang="ts">
  // 原文显示：占位符变成带编号的小块（点击插入），术语加下划线（点击插入译名）。
  let {
    text,
    placeholders = [],
    terms = [],
    onInsert,
  }: {
    text: string;
    placeholders?: string[];
    terms?: { source: string; target: string }[];
    onInsert?: (s: string) => void;
  } = $props();

  type Seg = { t: string; ph?: number; term?: string };

  function segments(s: string): Seg[] {
    const marks: { a: number; b: number; ph?: number; term?: string }[] = [];
    placeholders.forEach((p, i) => {
      let at = s.indexOf(p);
      while (at >= 0) {
        marks.push({ a: at, b: at + p.length, ph: i + 1 });
        at = s.indexOf(p, at + p.length);
      }
    });
    const lower = s.toLowerCase();
    for (const t of [...terms].sort((x, y) => y.source.length - x.source.length)) {
      const needle = t.source.toLowerCase();
      if (!needle) continue;
      let at = lower.indexOf(needle);
      while (at >= 0) {
        const b = at + needle.length;
        const word = (c: string | undefined) => !!c && /[\p{L}\p{N}_]/u.test(c);
        if (!word(s[at - 1]) && !word(s[b]) && !marks.some((m) => at < m.b && b > m.a)) marks.push({ a: at, b, term: t.target });
        at = lower.indexOf(needle, b);
      }
    }
    marks.sort((x, y) => x.a - y.a);
    const out: Seg[] = [];
    let last = 0;
    for (const m of marks) {
      if (m.a < last) continue;
      if (m.a > last) out.push({ t: s.slice(last, m.a) });
      out.push({ t: s.slice(m.a, m.b), ph: m.ph, term: m.term });
      last = m.b;
    }
    if (last < s.length) out.push({ t: s.slice(last) });
    return out;
  }

  const segs = $derived(segments(text));
</script>

<span class="srct">{#each segs as g}{#if g.ph}<button class="ph" type="button" title="插入（Ctrl+Shift+{g.ph}）" onclick={() => onInsert?.(g.t)}>{g.t}<sup>{g.ph}</sup></button>{:else if g.term}<button class="term" type="button" title="术语：{g.term}（点击插入）" onclick={() => onInsert?.(g.term!)}>{g.t}</button>{:else}{g.t}{/if}{/each}</span>

<style>
  .srct { white-space: pre-wrap; word-break: break-word; }
  .ph { font: 12px ui-monospace, Consolas, monospace; padding: 0 4px; margin: 0 1px; border-radius: 4px; border: 1px solid var(--warn); background: var(--warn-bg); color: var(--warn); cursor: pointer; line-height: 18px; }
  .ph sup { font-size: 9px; margin-left: 1px; }
  .term { font: inherit; color: inherit; background: none; border: 0; padding: 0; border-bottom: 2px solid var(--info); cursor: pointer; }
  .term:hover { background: var(--info-bg); }
</style>

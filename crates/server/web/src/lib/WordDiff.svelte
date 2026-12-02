<script lang="ts">
  // 词级对比：把旧英文和新英文切成词与标点，用最长公共子序列标出删掉和新增的部分。
  let { old, now }: { old: string; now: string } = $props();

  type Part = { t: string; k: 'same' | 'del' | 'ins' };

  function split(s: string): string[] {
    return s.match(/\s+|[\p{L}\p{N}_]+|[^\s\p{L}\p{N}_]/gu) ?? [];
  }

  function diff(a: string[], b: string[]): Part[] {
    const n = a.length, m = b.length;
    if (n * m > 400000) return [{ t: a.join(''), k: 'del' }, { t: b.join(''), k: 'ins' }];
    const dp = Array.from({ length: n + 1 }, () => new Uint32Array(m + 1));
    for (let i = n - 1; i >= 0; i--)
      for (let j = m - 1; j >= 0; j--) dp[i][j] = a[i] === b[j] ? dp[i + 1][j + 1] + 1 : Math.max(dp[i + 1][j], dp[i][j + 1]);
    const out: Part[] = [];
    const push = (t: string, k: Part['k']) => {
      const last = out[out.length - 1];
      if (last && last.k === k) last.t += t;
      else out.push({ t, k });
    };
    let i = 0, j = 0;
    while (i < n && j < m) {
      if (a[i] === b[j]) { push(a[i], 'same'); i++; j++; }
      else if (dp[i + 1][j] >= dp[i][j + 1]) push(a[i++], 'del');
      else push(b[j++], 'ins');
    }
    while (i < n) push(a[i++], 'del');
    while (j < m) push(b[j++], 'ins');
    return out;
  }

  const parts = $derived(diff(split(old), split(now)));
</script>

<span class="wd">{#each parts as p}<span class={p.k}>{p.t}</span>{/each}</span>

<style>
  .wd { white-space: pre-wrap; word-break: break-word; }
  .del { background: var(--danger-bg); color: var(--danger); text-decoration: line-through; }
  .ins { background: var(--ok-bg); color: var(--ok); }
</style>

// 引擎类型目录：添加引擎时的分组选项、OpenAI 兼容厂商预设、URL 归一化与人话错误提示。

import type { EngineKind } from './types';

export type PresetGroup = 'llm' | 'mt';
export type RecRegion = 'global' | 'cn';

export interface Preset {
  /** 新建时的默认名称（也是配置里的 id）。 */
  id: string;
  group: PresetGroup;
  kind: EngineKind;
  name: string;
  /** 在选择卡片上的一句话。 */
  blurb: string;
  tag: string;
  tagCls: '' | 'ok' | 'info';
  /** 切换到特定地区推荐时覆盖的标签与排序权重。 */
  cnTag?: string;
  cnTagCls?: '' | 'ok' | 'info';
  cnBlurb?: string;
  globalOrder?: number;
  cnOrder?: number;
  needs: string;
  keyLabel?: string;
  secretLabel?: string;
  /** 本地服务（Key 选填，支持端口运行检测）。 */
  localService?: 'ollama' | 'lmstudio';
  regions?: { value: string; label: string }[];
  region?: string;
  base_url?: string;
  model?: string;
  /** 自定义认证请求头名（如 Dots / Azure 用 `api-key`）；留空表示标准 `Authorization: Bearer`。 */
  auth_header?: string;
  /** 推理模型思考开关/等级：`off` / `low` / `medium` / `high`。 */
  thinking?: string;
  monthly?: number;
  /** 申请密钥的页面。 */
  help?: string;
  keyHint?: string;
}

export const DEFAULT_TEST_SAMPLE = 'Deals {0} damage to <color=#ff0>undead</color>.';

export const PRESETS: Preset[] = [
  // ── AI 大模型（默认优先全球通用，可按地区切换）──
  {
    id: 'openai', group: 'llm', kind: 'openai', name: 'OpenAI 兼容 / 中转站', tag: '通用推荐', tagCls: 'ok',
    blurb: '支持 OpenAI、Gemini、OpenRouter、中转站等大多数地区可用接口', needs: '支持厂商预设与自动拉取模型', keyLabel: 'API Key',
    base_url: 'https://openrouter.ai/api/v1', model: '',
    globalOrder: 1, cnOrder: 4, cnTag: '通用', cnTagCls: 'info',
  },
  {
    id: 'deepseek', group: 'llm', kind: 'openai', name: 'DeepSeek', tag: '高性价比', tagCls: 'ok',
    blurb: '性价比高、响应快，懂游戏语境与术语（大部分地区可用）', needs: '需要：API Key', keyLabel: 'API Key',
    base_url: 'https://api.deepseek.com/v1', model: 'deepseek-chat',
    help: 'https://platform.deepseek.com/api_keys',
    keyHint: 'deepseek-chat 速度快、适合批量精修',
    globalOrder: 2, cnOrder: 1, cnTag: '直连推荐', cnTagCls: 'ok', cnBlurb: '国内直连、支持微信/支付宝，性价比高',
  },
  {
    id: 'ollama', group: 'llm', kind: 'openai', name: '本地 Ollama', tag: '本机免费', tagCls: 'info',
    blurb: '不联网、不花钱、无地区限制，需要本地显卡', needs: '本机 11434 端口 · Key 选填', localService: 'ollama',
    keyLabel: 'API Key',
    base_url: 'http://127.0.0.1:11434/v1', model: 'qwen2.5:7b',
    help: 'https://ollama.com/download',
    globalOrder: 3, cnOrder: 5,
  },
  {
    id: 'lmstudio', group: 'llm', kind: 'openai', name: '本地 LM Studio', tag: '本机免费', tagCls: 'info',
    blurb: '图形化管理本地模型，无地区限制', needs: '本机 1234 端口 · Key 选填', localService: 'lmstudio',
    keyLabel: 'API Key',
    base_url: 'http://127.0.0.1:1234/v1', model: '',
    help: 'https://lmstudio.ai/',
    globalOrder: 4, cnOrder: 6,
  },
  {
    id: 'siliconflow', group: 'llm', kind: 'openai', name: '硅基流动', tag: '多模型', tagCls: 'info',
    blurb: '聚合 Qwen / DeepSeek 等热门开源模型', needs: '需要：API Key', keyLabel: 'API Key',
    base_url: 'https://api.siliconflow.cn/v1', model: 'Qwen/Qwen2.5-72B-Instruct',
    help: 'https://cloud.siliconflow.cn/account/ak',
    keyHint: '注册即可创建 API Key，部分 Qwen / DeepSeek 模型提供免费额度',
    globalOrder: 5, cnOrder: 2, cnTag: '直连可用', cnTagCls: 'ok', cnBlurb: '国内直连，聚合 Qwen / DeepSeek 等热门模型',
  },
  {
    id: 'dots', group: 'llm', kind: 'openai', name: 'Dots（点点）', tag: '免费体验', tagCls: 'info',
    blurb: 'Dots Studio 开放平台，512K 上下文', needs: '需要：API Key（api-key 头）', keyLabel: 'API Key',
    base_url: 'https://note3-prev-api.askdiandian.com/v1', model: 'dots3-note-prev',
    auth_header: 'api-key', thinking: 'off',
    help: 'https://dots.ai/platform/docs',
    keyHint: '已自动配置 api-key 请求头与关闭深度思考（批量翻译更快）；默认模型 dots3-note-prev',
    globalOrder: 6, cnOrder: 3, cnTag: '直连体验', cnTagCls: 'ok',
  },

  // ── 传统机翻（默认优先全球通用，可按地区切换）──
  {
    id: 'microsoft', group: 'mt', kind: 'microsoft', name: '微软翻译', tag: '全球推荐', tagCls: 'ok',
    blurb: '全球大部分国家可用，每月 200 万字免费，质量稳定', needs: '需要：Key + 地域', keyLabel: 'Key', monthly: 2_000_000,
    regions: [
      { value: 'eastasia', label: 'eastasia（香港）' },
      { value: 'southeastasia', label: 'southeastasia（新加坡）' },
      { value: 'global', label: 'global' },
      { value: 'japaneast', label: 'japaneast（东京）' },
    ],
    region: 'global',
    help: 'https://learn.microsoft.com/azure/ai-services/translator/create-translator-resource',
    keyHint: 'Azure 门户 → 翻译器资源 → 密钥和终结点，复制「密钥 1」；地域要和资源一致',
    globalOrder: 1, cnOrder: 3, cnTag: '额度高', cnTagCls: 'info',
  },
  {
    id: 'deepl', group: 'mt', kind: 'deepl', name: 'DeepL', tag: '质量佳', tagCls: 'info',
    blurb: '每月 50 万字免费，句子通顺（支持多数地区）', needs: '需要：Authentication Key', keyLabel: 'Authentication Key', monthly: 500_000,
    help: 'https://www.deepl.com/your-account/keys', keyHint: '免费版的密钥以 :fx 结尾',
    globalOrder: 2, cnOrder: 4,
  },
  {
    id: 'google', group: 'mt', kind: 'google', name: 'Google 翻译', tag: '多语种', tagCls: '',
    blurb: '全球多语言支持，需要开通 Cloud Translation', needs: '需要：API Key', keyLabel: 'API Key', monthly: 500_000,
    help: 'https://console.cloud.google.com/apis/credentials',
    globalOrder: 3, cnOrder: 5,
  },
  {
    id: 'tencent', group: 'mt', kind: 'tencent', name: '腾讯翻译', tag: '500万/月', tagCls: '',
    blurb: '每月 500 万字免费，需腾讯云账号', needs: '需要：SecretId + SecretKey',
    keyLabel: 'SecretId', secretLabel: 'SecretKey',
    monthly: 5_000_000, region: 'ap-guangzhou',
    regions: [
      { value: 'ap-guangzhou', label: 'ap-guangzhou（广州）' },
      { value: 'ap-shanghai', label: 'ap-shanghai（上海）' },
      { value: 'ap-beijing', label: 'ap-beijing（北京）' },
    ],
    help: 'https://console.cloud.tencent.com/cam/capi',
    keyHint: '请先在腾讯云控制台开通「机器翻译 TMT」服务（每月 500 万字免费），再到访问管理获取 SecretId / SecretKey',
    globalOrder: 4, cnOrder: 1, cnTag: '直连推荐', cnTagCls: 'ok', cnBlurb: '国内直连，每月 500 万字免费',
  },
  {
    id: 'baidu', group: 'mt', kind: 'baidu', name: '百度翻译', tag: '机翻', tagCls: '',
    blurb: '有免费额度，需百度开放平台账号', needs: '需要：APP ID + 密钥', keyLabel: 'APP ID', secretLabel: '密钥', monthly: 50_000,
    help: 'https://fanyi-api.baidu.com/manage/developer',
    keyHint: '在百度翻译开放平台开通「通用翻译 API」，完成实名/高级认证可提升免费额度',
    globalOrder: 5, cnOrder: 2, cnTag: '直连可用', cnTagCls: 'info', cnBlurb: '国内直连，有免费额度',
  },
];

export const LLM_PRESETS = PRESETS.filter((p) => p.group === 'llm');
export const MT_PRESETS = PRESETS.filter((p) => p.group === 'mt');

export function presetsFor(group: PresetGroup, region: RecRegion): Preset[] {
  return PRESETS
    .filter((p) => p.group === group)
    .map((p) => {
      if (region === 'cn') {
        return {
          ...p,
          tag: p.cnTag ?? p.tag,
          tagCls: p.cnTagCls ?? p.tagCls,
          blurb: p.cnBlurb ?? p.blurb,
        };
      }
      return p;
    })
    .sort((a, b) => {
      const oa = region === 'cn' ? (a.cnOrder ?? 99) : (a.globalOrder ?? 99);
      const ob = region === 'cn' ? (b.cnOrder ?? 99) : (b.globalOrder ?? 99);
      return oa - ob;
    });
}

export interface LlmServicePreset {
  id: string;
  label: string;
  base_url: string;
  model: string;
  auth_header?: string;
  thinking?: string;
  help?: string;
  local?: boolean;
  modelPlaceholder?: string;
  modelHint?: string;
}

/** OpenAI 兼容厂商一键预设胶囊。 */
export const LLM_SERVICES: LlmServicePreset[] = [
  { id: 'siliconflow', label: '硅基流动', base_url: 'https://api.siliconflow.cn/v1', model: 'Qwen/Qwen2.5-72B-Instruct', help: 'https://cloud.siliconflow.cn/account/ak' },
  { id: 'deepseek', label: 'DeepSeek', base_url: 'https://api.deepseek.com/v1', model: 'deepseek-chat', help: 'https://platform.deepseek.com/api_keys' },
  {
    id: 'dots', label: 'Dots（点点）', base_url: 'https://note3-prev-api.askdiandian.com/v1', model: 'dots3-note-prev',
    auth_header: 'api-key', thinking: 'off', help: 'https://dots.ai/platform/docs',
    modelHint: 'Dots API 使用 api-key 请求头（已自动配置），并默认关闭深度思考以提速',
  },
  { id: 'openrouter', label: 'OpenRouter', base_url: 'https://openrouter.ai/api/v1', model: 'deepseek/deepseek-chat', help: 'https://openrouter.ai/keys' },
  { id: 'gemini', label: 'Gemini', base_url: 'https://generativelanguage.googleapis.com/v1beta/openai', model: 'gemini-2.5-flash', help: 'https://aistudio.google.com/apikey' },
  {
    id: 'volcengine', label: '火山方舟', base_url: 'https://ark.cn-beijing.volces.com/api/v3', model: '',
    help: 'https://console.volcengine.com/ark',
    modelPlaceholder: 'ep-2025xxxx-xxxxx',
    modelHint: '火山方舟请填写推理接入点 ID（如 ep-2025xxxx-xxxxx），或填写已开通的 Model ID',
  },
  { id: 'lmstudio', label: 'LM Studio', base_url: 'http://127.0.0.1:1234/v1', model: '', help: 'https://lmstudio.ai/', local: true },
  { id: 'ollama', label: 'Ollama', base_url: 'http://127.0.0.1:11434/v1', model: 'qwen2.5:7b', help: 'https://ollama.com/download', local: true },
];

export const PROMPT_PRESETS: { id: string; label: string; text: string }[] = [
  { id: 'default', label: '默认', text: '' },
  { id: 'scifi', label: '科幻硬核', text: '用词偏硬核工业与军事科幻风格，武器、设备与医学术语准确干练，避免过度口语化。' },
  { id: 'fantasy', label: '奇幻史诗', text: '用词契合奇幻世界观，法术、装备与头衔富有韵味，对话自然有代入感。' },
  { id: 'ui', label: '简洁 UI', text: '按钮、菜单与状态栏文本极度精炼，尽量控制在 4~8 个汉字以内，避免长句。' },
  { id: 'keep_en', label: '保留型号缩写', text: '未出现在术语表中的型号、代号与常见缩写（如 Mk.II、MK-4、EMP、HUD）保留英文不硬译。' },
];

export const KIND_NAME: Record<EngineKind, string> = {
  microsoft: '微软翻译', deepl: 'DeepL', google: 'Google 翻译', tencent: '腾讯翻译', baidu: '百度翻译', openai: '大模型',
};

/** 归一化 Base URL：剥离误粘贴的 /chat/completions、/models 等后缀与末尾斜杠。 */
export function normalizeBaseUrl(raw: string): string {
  let s = raw.trim().replace(/\/+$/, '');
  const suffixes = ['/chat/completions', '/completions', '/models', '/embeddings'];
  let changed = true;
  while (changed) {
    changed = false;
    const low = s.toLowerCase();
    for (const suf of suffixes) {
      if (low.endsWith(suf)) {
        s = s.slice(0, s.length - suf.length).replace(/\/+$/, '');
        changed = true;
        break;
      }
    }
  }
  return s;
}

/** IPv4 是否为回环 / 私网 / 链路本地 / 未指定地址（与后端 is_local_base_url 同口径）。 */
function isLocalIpv4(host: string): boolean {
  const parts = host.split('.');
  if (parts.length !== 4) return false;
  // 后端按 IP 字面量解析，前导零（如 127.000.0.1）不是合法 IPv4，同样拒绝。
  const octets = parts.map((p) => (/^(0|[1-9]\d{0,2})$/.test(p) ? Number(p) : NaN));
  if (octets.some((n) => Number.isNaN(n) || n > 255)) return false;
  const [a, b] = octets as [number, number, number, number];
  return (
    a === 127 ||
    a === 10 ||
    (a === 172 && b >= 16 && b <= 31) ||
    (a === 192 && b === 168) ||
    (a === 169 && b === 254) ||
    host === '0.0.0.0'
  );
}

/**
 * 判断是否为本机或局域网地址（Key 选填）。
 * 判定口径必须与后端 `is_local_base_url` 一致，否则界面说「本地、Key 选填」、
 * 后端却按远程要求密钥（或反过来）。注意 userinfo 不是主机：
 * `http://192.168.1.1@evil.example` 的主机是 evil.example，不是局域网。
 */
export function isLocal(base?: string | null): boolean {
  if (!base) return false;
  const trimmed = base.trim().toLowerCase();
  const rest = trimmed.replace(/^https?:\/\//, '');
  const authority = rest.split(/[/?#]/)[0] ?? '';
  const hostPort = authority.slice(authority.lastIndexOf('@') + 1);
  const rawHost = hostPort.startsWith('[')
    ? (hostPort.slice(1).split(']')[0] ?? '')
    : (hostPort.split(':')[0] ?? '');
  const host = rawHost.replace(/\.+$/, '');
  if (host === 'localhost' || host.endsWith('.localhost')) return true;
  if (host.includes(':')) {
    // IPv6：回环 / 未指定 / 唯一本地 fc00::/7 / 链路本地 fe80::/10 / IPv4-mapped。
    if (host === '::1' || host === '::') return true;
    if (/^0(?::0)*:1$/.test(host) || /^0(?::0)*$/.test(host)) return true;
    const mapped = host.match(/^::ffff:(\d+\.\d+\.\d+\.\d+)$/);
    if (mapped) return isLocalIpv4(mapped[1] as string);
    const mappedHex = host.match(/^::ffff:([0-9a-f]{1,4}):([0-9a-f]{1,4})$/);
    if (mappedHex) {
      const hi = parseInt(mappedHex[1] as string, 16);
      const lo = parseInt(mappedHex[2] as string, 16);
      return isLocalIpv4(`${hi >> 8}.${hi & 0xff}.${lo >> 8}.${lo & 0xff}`);
    }
    if (!/^[0-9a-f:]+$/.test(host)) return false;
    const first = parseInt(host.split(':')[0] || '0', 16);
    return (first & 0xfe00) === 0xfc00 || (first & 0xffc0) === 0xfe80;
  }
  return isLocalIpv4(host);
}

export function localServiceOf(base?: string | null): 'ollama' | 'lmstudio' | null {
  if (!base || !isLocal(base)) return null;
  if (/:1234(\/|$)/.test(base)) return 'lmstudio';
  if (/:11434(\/|$)/.test(base)) return 'ollama';
  return null;
}

/** 失败原因 → 人话排查建议。优先使用后端返回的 advice。 */
export function advise(code: string, local: boolean, serverAdvice?: string): string {
  if (serverAdvice) return serverAdvice;
  switch (code) {
    case 'auth': return 'API Key 无效、已过期，或当前令牌没有该模型权限（401/403）：请检查密钥与中转站分组权限。';
    case 'nokey': return '还没填密钥（本机 Ollama / LM Studio 可留空）。';
    case 'quota': return '账户余额不足或本月免费额度已用完（402）：请充值或换用其他引擎。';
    case 'not_found': return '地址或模型不存在（404）：检查是否漏了 /v1、多填了 /chat/completions，或模型名拼写有误。';
    case 'rate': return '请求过于频繁被限流（429）：请稍等再试或更换模型。';
    case 'timeout': return '请求超时：检查网络与代理；推理模型或本地模型首次加载较慢可稍后重试。';
    case 'network': return local ? '本地服务未启动或端口不对（Ollama 11434 / LM Studio 1234），请先启动再试。' : '连不上服务器：检查 Base URL、网络或代理设置。';
    case 'server': return '对方服务端 5xx 出错，稍后再试或更换模型。';
    case 'client': return '请求参数被拒（400）：可能是模型不支持 JSON 模式（尝试取消勾选「要求返回 JSON」）或地域/模型名不对。';
    case 'bad': return '返回内容异常：确认地址是 OpenAI 兼容接口，或关闭「要求返回 JSON」重试。';
    default: return '';
  }
}

/** 下个月 1 日（额度恢复日）。 */
export function nextReset(): string {
  const d = new Date();
  return `${d.getMonth() === 11 ? 1 : d.getMonth() + 2} 月 1 日`;
}

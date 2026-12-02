// 引擎类型目录：添加引擎时的选项、每种需要填什么、去哪里拿密钥。

import type { EngineKind } from './types';

export interface Preset {
  /** 新建时的默认名称（也是配置里的 id）。 */
  id: string;
  kind: EngineKind;
  name: string;
  /** 在选择卡片上的一句话。 */
  blurb: string;
  tag: string;
  tagCls: '' | 'ok' | 'info';
  needs: string;
  keyLabel?: string;
  secretLabel?: string;
  /** 不需要密钥（本地模型）。 */
  noKey?: boolean;
  regions?: { value: string; label: string }[];
  region?: string;
  base_url?: string;
  model?: string;
  monthly?: number;
  /** 申请密钥的页面。 */
  help?: string;
  keyHint?: string;
}

export const PRESETS: Preset[] = [
  {
    id: 'microsoft', kind: 'microsoft', name: '微软翻译', tag: '推荐先加', tagCls: 'ok',
    blurb: '每月 200 万字免费', needs: '需要：key + 地域', keyLabel: 'Key', monthly: 2_000_000,
    regions: [
      { value: 'eastasia', label: 'eastasia（香港）' }, { value: 'southeastasia', label: 'southeastasia（新加坡）' },
      { value: 'global', label: 'global' }, { value: 'japaneast', label: 'japaneast（东京）' },
    ],
    region: 'eastasia',
    help: 'https://learn.microsoft.com/zh-cn/azure/ai-services/translator/create-translator-resource',
    keyHint: 'Azure 门户 → 翻译器资源 → 密钥和终结点，复制「密钥 1」；地域要和资源一致',
  },
  {
    id: 'deepl', kind: 'deepl', name: 'DeepL', tag: '机翻', tagCls: '',
    blurb: '每月 50 万字免费，句子通顺', needs: '需要：Authentication Key', keyLabel: 'Authentication Key', monthly: 500_000,
    help: 'https://www.deepl.com/your-account/keys', keyHint: '免费版的密钥以 :fx 结尾',
  },
  {
    id: 'deepseek', kind: 'openai', name: 'DeepSeek', tag: '精修', tagCls: 'info',
    blurb: '按量付费，懂上下文、统一术语', needs: '需要：API key', keyLabel: 'API key',
    base_url: 'https://api.deepseek.com/v1', model: 'deepseek-chat', help: 'https://platform.deepseek.com/api_keys',
  },
  {
    id: 'tencent', kind: 'tencent', name: '腾讯翻译', tag: '机翻', tagCls: '',
    blurb: '国内直连，每月 500 万字免费', needs: '需要：SecretId + SecretKey', keyLabel: 'SecretId', secretLabel: 'SecretKey',
    monthly: 5_000_000, region: 'ap-guangzhou',
    regions: [{ value: 'ap-guangzhou', label: 'ap-guangzhou' }, { value: 'ap-shanghai', label: 'ap-shanghai' }, { value: 'ap-beijing', label: 'ap-beijing' }],
    help: 'https://console.cloud.tencent.com/cam/capi',
  },
  {
    id: 'openai', kind: 'openai', name: 'OpenAI 兼容', tag: '精修', tagCls: 'info',
    blurb: 'OpenAI、硅基流动、OpenRouter、Gemini…', needs: '需要：地址 + key + 模型名', keyLabel: 'API key',
    base_url: 'https://api.openai.com/v1', model: 'gpt-4o-mini',
  },
  {
    id: 'ollama', kind: 'openai', name: '本地 Ollama', tag: '精修 · 免费', tagCls: 'info',
    blurb: '不联网、不花钱，需要显卡', needs: '本机 11434 端口', noKey: true,
    base_url: 'http://127.0.0.1:11434/v1', model: 'qwen2.5:7b', help: 'https://ollama.com/download',
  },
  {
    id: 'baidu', kind: 'baidu', name: '百度翻译', tag: '机翻', tagCls: '',
    blurb: '国内直连，有免费额度', needs: '需要：APP ID + 密钥', keyLabel: 'APP ID', secretLabel: '密钥', monthly: 50_000,
    help: 'https://fanyi-api.baidu.com/manage/developer',
  },
  {
    id: 'google', kind: 'google', name: 'Google 翻译', tag: '机翻', tagCls: '',
    blurb: '需要开通 Cloud Translation', needs: '需要：API key', keyLabel: 'API key', monthly: 500_000,
    help: 'https://console.cloud.google.com/apis/credentials',
  },
];

/** OpenAI 兼容服务的常用地址，选了自动填地址和模型。 */
export const LLM_SERVICES: { label: string; base_url: string; model: string; help?: string }[] = [
  { label: 'DeepSeek', base_url: 'https://api.deepseek.com/v1', model: 'deepseek-chat', help: 'https://platform.deepseek.com/api_keys' },
  { label: 'OpenAI', base_url: 'https://api.openai.com/v1', model: 'gpt-4o-mini', help: 'https://platform.openai.com/api-keys' },
  { label: '硅基流动', base_url: 'https://api.siliconflow.cn/v1', model: 'Qwen/Qwen2.5-72B-Instruct', help: 'https://cloud.siliconflow.cn/account/ak' },
  { label: 'OpenRouter', base_url: 'https://openrouter.ai/api/v1', model: 'deepseek/deepseek-chat', help: 'https://openrouter.ai/keys' },
  { label: 'Gemini', base_url: 'https://generativelanguage.googleapis.com/v1beta/openai', model: 'gemini-2.5-flash', help: 'https://aistudio.google.com/apikey' },
  { label: '本地 Ollama', base_url: 'http://127.0.0.1:11434/v1', model: 'qwen2.5:7b', help: 'https://ollama.com/download' },
];

export const KIND_NAME: Record<EngineKind, string> = {
  microsoft: '微软翻译', deepl: 'DeepL', google: 'Google 翻译', tencent: '腾讯翻译', baidu: '百度翻译', openai: '大模型',
};

export function isLocal(base?: string | null) {
  return !!base && /^https?:\/\/(127\.0\.0\.1|localhost)(:|\/)/.test(base);
}

/** 失败原因 → 下一步怎么做（一句话）。 */
export function advise(code: string, local: boolean): string {
  switch (code) {
    case 'auth': return '密钥不对或没开通这个服务：检查是否复制完整';
    case 'nokey': return '还没填密钥';
    case 'quota': return '额度用完了。下月 1 日恢复，期间由下一个引擎接手';
    case 'rate': return '请求太快被限流，稍等再试';
    case 'network': return local ? 'Ollama 没在运行：先启动 Ollama 再试' : '连不上：检查网络、代理或地址';
    case 'server': return '对方服务出错，稍后再试';
    case 'client': return '请求被拒：检查地域、模型名或地址';
    case 'bad': return '返回内容不对：检查地址是不是 OpenAI 兼容接口';
    default: return '';
  }
}

/** 下个月 1 日（额度恢复日）。 */
export function nextReset(): string {
  const d = new Date();
  return `${d.getMonth() === 11 ? 1 : d.getMonth() + 2} 月 1 日`;
}

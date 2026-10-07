const tasks: Record<string, string> = {
  created: "待开始",
  running: "运行中",
  succeeded: "已完成",
  failed: "失败",
  halted: "已暂停",
  aborted: "已停止",
};
export function taskStatusLabel(status: string | null | undefined): string {
  return status ? (tasks[status] ?? status) : "待开始";
}
export function connectionDetailLabel(detail: string): string {
  const labels: Record<string, string> = {
    "request timeout": "请求超时，请重试",
    "connection closed": "连接已断开",
    "connection error": "连接失败",
    "websocket open timeout": "连接超时",
    "websocket error": "连接失败",
    "not a polaris server": "该地址没有运行 Polaris",
    "URL must use http(s):// or ws(s)://": "请输入 http、https、ws 或 wss 地址",
  };
  return labels[detail] ?? detail;
}
export function protocolLabel(protocol: string): string {
  return (
    (
      {
        chat_gpt: "ChatGPT",
        anthropic: "Anthropic",
        open_ai: "OpenAI Responses",
        open_ai_cc: "OpenAI Chat Completions",
        gemini: "Gemini",
        ollama: "Ollama",
        xai: "xAI",
        deep_seek: "DeepSeek",
      } as Record<string, string>
    )[protocol] ?? protocol
  );
}
export function interventionLabel(level: string): string {
  return (
    (
      {
        allow: "继续",
        remind: "提醒",
        correct: "修正",
        terminate: "终止",
      } as Record<string, string>
    )[level] ?? level
  );
}
export function roleLabel(role: string): string {
  return (
    (
      {
        executor: "执行者",
        quality_gate: "质检负责人",
        goal_keeper: "项目负责人",
        tech_director: "技术负责人",
      } as Record<string, string>
    )[role] ?? role
  );
}

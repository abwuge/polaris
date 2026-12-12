const tasks: Record<string, string> = {
  pending: "待开始",
  created: "待开始",
  running: "运行中",
  succeeded: "已完成",
  failed: "失败",
  halted: "已暂停",
  aborted: "已停止",
};

const agentStatuses: Record<string, string> = {
  pending: "待开始",
  running: "进行中",
  waiting: "等待子任务",
  succeeded: "已完成",
  failed: "失败",
  cancelled: "已停止",
};

const deviations: Record<string, string> = {
  none: "正常",
  slight: "轻微偏离",
  moderate: "中度偏离",
  severe: "严重偏离",
};

const memoryStatuses: Record<string, string> = {
  active: "有效",
  tentative: "暂定",
  conflict: "存在冲突",
  archived: "已归档",
  deleted: "已删除",
};

const jobStatuses: Record<string, string> = {
  pending: "排队中",
  running: "处理中",
  succeeded: "已完成",
  completed: "已完成",
  failed: "失败",
};

const efforts: Record<string, string> = {
  none: "关闭",
  minimal: "极低",
  low: "低",
  medium: "中",
  high: "高",
  xhigh: "超高",
  max: "最大",
  ultra: "极限",
  persistent: "持续",
};

export function effortLabel(level: string): string {
  return Object.hasOwn(efforts, level) ? efforts[level] : level;
}

export function taskStatusLabel(status: string | null | undefined): string {
  return status ? (tasks[status] ?? status) : "待开始";
}

export function agentStatusLabel(status: string | null | undefined): string {
  return status ? (agentStatuses[status] ?? status) : "待开始";
}

export function deviationLabel(level: string): string {
  return deviations[level] ?? level;
}

export function memoryStatusLabel(status: string): string {
  return memoryStatuses[status] ?? status;
}

export function jobStatusLabel(status: string): string {
  return jobStatuses[status] ?? status;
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

export function interventionLabel(level: string): string {
  return (
    (
      {
        allow: "继续执行",
        remind: "提醒校正",
        correct: "主动修正",
        terminate: "终止任务",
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
        reflection: "记忆反思",
        assistant: "助理",
        tech_director: "技术负责人",
      } as Record<string, string>
    )[role] ?? role
  );
}

export { memoryStatuses };

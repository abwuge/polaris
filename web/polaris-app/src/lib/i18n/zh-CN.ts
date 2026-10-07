export const zhCN = {
  app: {
    title: "Polaris",
    subtitle: "目标守护控制台",
    eyebrow: "Polaris"
  },
  nav: {
    main: "主导航",
    company: "公司",
    tasks: "任务",
    providers: "模型",
    settings: "设置"
  },
  common: {
    add: "添加",
    addServer: "添加服务器",
    advanced: "高级",
    assistantFirst: "助理优先",
    auto: "自动",
    basic: "基础",
    close: "关闭",
    delete: "删除",
    new: "新建",
    none: "无",
    offline: "离线",
    refresh: "刷新",
    save: "保存",
    stop: "停止",
    theme: "主题",
    dayMode: "日间模式",
    nightMode: "夜间模式",
    unknown: "未知"
  },
  connection: {
    title: "连接",
    noSavedServers: "暂无已保存连接。",
    tokenRequired: "需要填写访问令牌。",
    probing: "正在探测服务器...",
    usingRoot: "使用 Polaris 根节点...",
    connectingTo: (label: string) => `正在连接 ${label}...`,
    directOpen: "直连通道已打开",
    websocketOpen: "网页通道已打开",
    notConnected: "未连接。",
    authRejected: (reason: string) => `认证被拒绝：${reason}`,
    connectFailed: (reason: string) => `连接失败：${reason}`,
    probeFailed: (reason: string) => `探测失败：${reason}`,
    removeProfile: "移除服务器",
    modalTitle: "添加服务器",
    connectAnyway: "仍然连接",
    saveAndConnect: "保存并连接",
    details: {
      "opening websocket": "正在打开网页通道",
      "websocket open": "网页通道已打开",
      "opening signaling websocket": "正在打开信令通道",
      "signaling websocket open": "信令通道已打开",
      "sending browser ICE candidate": "正在发送浏览器连接候选",
      "received server ICE candidate": "已收到服务器连接候选",
      "received WebRTC answer": "已收到直连应答",
      "creating WebRTC offer": "正在创建直连请求",
      "sent WebRTC offer": "已发送直连请求",
      "waiting for direct data channel": "等待直连数据通道",
      "direct data channel open": "直连数据通道已打开",
      "connection closed": "连接已关闭",
      "connection error": "连接错误",
      "unexpected signaling frame": "收到异常信令帧",
      "signaling websocket closed": "信令通道已关闭",
      "signaling websocket error": "信令通道错误",
      "webrtc answer timeout": "直连应答超时",
      "datachannel open timeout": "直连数据通道打开超时",
      "datachannel error": "直连数据通道错误",
      "datachannel closed before open": "直连数据通道打开前已关闭",
      "not a polaris server": "不是 Polaris 服务器",
      "URL must use http(s):// or ws(s)://": "地址必须使用 http(s):// 或 ws(s)://"
    },
    dynamicDetails: {
      channelOpenTimeout: (label: string) => `${label} 打开超时`,
      channelError: (label: string) => `${label} 错误`,
      channelClosedBeforeOpen: (label: string) => `${label} 打开前已关闭`
    },
    channels: {
      websocket: "网页通道",
      "signaling websocket": "信令通道"
    },
    fields: {
      label: "名称",
      serverUrl: "连接地址",
      token: "访问令牌"
    },
    placeholders: {
      label: "我的电脑",
      serverUrl: "留空则使用 Polaris 根节点"
    }
  },
  company: {
    title: "智能体公司",
    subtitle: "助理在前台接管对话，公司在后方按需展开。",
    lightFlow: "光流",
    topologyLabel: "智能体公司拓扑",
    task: "任务",
    status: "状态",
    events: "事件",
    context: "上下文",
    currentWork: "当前工作",
    guidance: "引导",
    guidancePlaceholder: "给当前角色补充方向、约束或提醒",
    taskDetail: "任务详情",
    send: "发送",
    activation: "激活",
    activationSubtitle: "子角色按任务需要出现，平时只保留顶层灰态骨架。",
    adaptive: "自适应",
    liveStream: "实时流",
    noLiveTask: "暂无任务流。",
    noOperations: "执行与遥测会在任务运行时出现。",
    selectTaskFirst: "请先选择或启动一个任务，再发送引导。",
    guidanceSent: (role: string) => `已发送给${role}。`,
    submitToAssistant: "交给助理",
    draftTask: "整理为任务",
    guidanceAccepted: "助理已接收需求，正在转交公司执行。",
    guidanceDrafted: "已保存为任务草稿，请连接后运行。",
    roleWaiting: "待命",
    roleInterrupted: "已中止",
    roleStatus: { running: "运行中", completed: "已完成", failed: "调用失败" },
    waitingForSignals: "等待公司回传执行信号",
    waitingForReview: "保持灰态，等待质检报告",
    currentTaskStatus: (task: string, status: string) => `当前任务 ${task} / ${status}`,
    telemetrySummary: (count: number, event: string) => `已采集 ${count} 条事件，最近一次为${event}`
  },
  tasks: {
    newTask: "新任务",
    run: "运行",
    goal: "目标",
    workspace: "工作目录",
    criteria: "验收标准",
    checks: "检查命令",
    history: "历史",
    detail: "任务详情",
    noTaskSelected: "未选择任务",
    noTasks: "暂无任务。",
    noEvents: "暂无事件。",
    noDecisions: "暂无决策。",
    events: "事件",
    decisions: "决策",
    steps: "步数",
    tokens: "令牌",
    seconds: "秒数",
    budget: "预算",
    goalRequired: "目标不能为空。",
    taskStarted: (id: string) => `任务已启动：${id}`,
    taskCompleted: (status: string) => `任务已完成：${status}`,
    alert: (kind: string) => `提醒：${kind}`,
    decision: (id: string) => `决策 ${id}`,
    checkpoint: (id: string) => `检查点 ${id}`,
    exitCode: (code: number, reason: string) => `退出码=${code} ${reason}`,
    placeholders: {
      goal: "实现目标，包含用户真正关心的结果",
      workspace: "/Users/name/project/repo",
      criteria: "每行一个验收标准",
      checks: "每行一个命令"
    }
  },
  providers: {
    profiles: "模型配置",
    assistantProvider: "助理模型",
    assistantProviderSubtitle: "普通模式只需要服务地址、密钥和模型名；公司内部角色会自动复用它。",
    noProviders: "暂无模型配置。",
    providerNameRequired: "需要填写名称。",
    endpointRequired: "需要填写服务地址。",
    modelRequired: "需要填写模型名。",
    saved: "助理模型已保存。",
    noModel: "未设置模型",
    keySaved: "密钥已保存",
    keyMissing: "缺少密钥",
    protocols: {
      anthropic: "Anthropic",
      open_ai: "OpenAI 响应接口",
      open_ai_cc: "OpenAI 聊天补全",
      gemini: "Gemini",
      ollama: "Ollama",
      xai: "xAI",
      deep_seek: "DeepSeek"
    },
    fields: {
      name: "名称",
      endpoint: "服务地址",
      apiKey: "密钥",
      model: "模型名",
      protocol: "协议"
    },
    placeholders: {
      name: "助理模型",
      endpoint: "https://api.openai.com/v1",
      apiKey: "留空则保留已有密钥",
      model: "gpt-5"
    }
  },
  settings: {
    assistantSettings: "助理设置",
    assistantSettingsSubtitle: "默认由助理控制公司；高级设置可为内部角色拆分模型配置和模型名。",
    saved: "助理设置已保存。",
    assistantProvider: "助理模型",
    autoFirstProvider: "自动选择第一个模型配置",
    defaultWorkspace: "默认工作目录",
    maxSteps: "最大步数",
    superviseEvery: "监管间隔",
    checkpointEvery: "检查点间隔",
    sandbox: "沙箱",
    local: "本地",
    docker: "容器",
    executorProvider: "执行模型",
    executorModel: "执行模型覆盖",
    goalKeeperProvider: "项目负责人模型",
    goalKeeperModel: "项目负责人模型覆盖",
    qualityGateProvider: "质检负责人模型",
    qualityGateModel: "质检负责人模型覆盖",
    techDirectorProvider: "技术负责人模型",
    techDirectorModel: "技术负责人模型覆盖",
    maxRevisions: "最多补做次数",
    dockerImage: "容器镜像",
    dockerMemory: "容器内存 MB",
    dockerCpus: "容器 CPU",
    providerDefault: "使用模型配置默认值"
  },
  roles: {
    assistant: {
      title: "助理",
      handle: "前台助理",
      layer: "前台入口",
      context: "用户入口，持有当前对话意图和任务草稿。",
      workRunning: "正在把用户意图转交给公司内部执行链。",
      workIdle: "待命，默认只激活助理光流。",
      statuses: {
        active: "工作中",
        offlineReady: "离线待命"
      }
    },
    company: {
      title: "公司",
      handle: "智能体公司",
      layer: "控制平面",
      context: "被助理直接控制的内部组织，默认对用户保持黑盒。",
      workIdle: "基础架构灰态常驻。",
      statuses: {
        engaged: "已接管",
        standingBy: "待命"
      }
    },
    goalKeeper: {
      title: "项目负责人",
      handle: "目标守护",
      layer: "决策层",
      context: "原始需求、验收标准、质检汇报。",
      workIdle: "只在异常、验收或用户介入时决策。",
      statuses: {
        reviewed: "已审阅",
        idle: "空闲"
      }
    },
    qualityGate: {
      title: "质检负责人",
      handle: "质量门禁",
      layer: "验证层",
      context: "验收标准、遥测事件流、任务进度。",
      workWatching: "按检查点审视执行是否偏离。",
      workIdle: "等待任务启动。",
      statuses: {
        reported: "已报告",
        watching: "观察中",
        idle: "空闲"
      }
    },
    techDirector: {
      title: "技术负责人",
      handle: "技术指挥",
      layer: "转译层",
      context: "项目负责人决策、当前代码状态摘要、纠偏指令。",
      workIdle: "只在需要纠偏时展开。",
      workDirecting: "生成纠偏指令。",
      statuses: {
        directing: "指挥中",
        idle: "空闲"
      }
    },
    executor: {
      title: "执行者",
      handle: "代码执行",
      layer: "执行层",
      context: "完整编码上下文、目标库、验收标准。",
      workRunning: "执行任务并持续自述当前动作。",
      workIdle: "按需激活，平时不显示。",
      statuses: {
        running: "运行中",
        hidden: "隐藏"
      }
    },
    telemetry: {
      title: "遥测",
      handle: "事件采集",
      layer: "观察层",
      context: "原始执行日志、结构化事件、异常规则。",
      workArmed: "等待第一条执行事件。",
      workIdle: "按需激活，平时不显示。",
      statuses: {
        streaming: "采集中",
        armed: "已准备",
        hidden: "隐藏"
      }
    }
  },
  statuses: {
    alert: {
      approval_needed: "需要审批",
      task_completed: "任务完成",
      help_needed: "需要协助"
    },
    connection: {
      idle: "未连接",
      connecting: "连接中",
      connected: "已连接",
      failed: "连接失败"
    },
    task: {
      pending: "等待中",
      running: "运行中",
      halted: "已暂停",
      succeeded: "已成功",
      failed: "已失败",
      aborted: "已中止"
    },
    eventKind: {
      role_activity: "角色活动",
      tool_call: "工具调用",
      self_report: "自述",
      anomaly_signal: "异常信号",
      intervention_applied: "干预",
      checkpoint_created: "检查点",
      executor_exited: "执行结束"
    },
    deviation: {
      none: "无偏离",
      slight: "轻微",
      moderate: "中等",
      severe: "严重"
    },
    intervention: {
      allow: "放行",
      remind: "提醒",
      correct: "纠正",
      terminate: "终止"
    }
  }
} as const;

export function serverErrorLabel(message: string): string {
  const known: Record<string, string> = {
    "Executor role not configured": "执行角色未配置，请先添加助理模型。",
    "Supervisor role not configured": "监管角色未配置，请先添加助理模型。",
    "QA role not configured": "质检角色未配置，请先添加助理模型。",
    "no provider configured": "未找到模型配置，请先添加助理模型。",
    "no model configured": "模型名为空，请在模型页填写模型名。"
  };
  for (const [needle, label] of Object.entries(known)) {
    if (message.includes(needle)) {
      return label;
    }
  }
  return message;
}

export function connectionStateLabel(state: keyof typeof zhCN.statuses.connection): string {
  return zhCN.statuses.connection[state] ?? state;
}

export function connectionDetailLabel(detail: string): string {
  const exact = zhCN.connection.details[detail as keyof typeof zhCN.connection.details];
  if (exact) {
    return exact;
  }
  for (const label of Object.keys(zhCN.connection.channels)) {
    const channel = zhCN.connection.channels[label as keyof typeof zhCN.connection.channels];
    if (detail === `${label} open timeout`) {
      return zhCN.connection.dynamicDetails.channelOpenTimeout(channel);
    }
    if (detail === `${label} error`) {
      return zhCN.connection.dynamicDetails.channelError(channel);
    }
    if (detail === `${label} closed before open`) {
      return zhCN.connection.dynamicDetails.channelClosedBeforeOpen(channel);
    }
  }
  return detail;
}

export function taskStatusLabel(status: string | null | undefined): string {
  if (!status) {
    return zhCN.tasks.noTaskSelected;
  }
  return zhCN.statuses.task[status as keyof typeof zhCN.statuses.task] ?? status;
}

export function eventKindLabel(kind: keyof typeof zhCN.statuses.eventKind): string {
  return zhCN.statuses.eventKind[kind] ?? kind;
}

export function alertKindLabel(kind: string): string {
  return zhCN.statuses.alert[kind as keyof typeof zhCN.statuses.alert] ?? kind;
}

export function protocolLabel(protocol: string): string {
  return zhCN.providers.protocols[protocol as keyof typeof zhCN.providers.protocols] ?? protocol;
}

export function deviationLabel(level: string): string {
  return zhCN.statuses.deviation[level as keyof typeof zhCN.statuses.deviation] ?? level;
}

export function interventionLabel(level: string): string {
  return zhCN.statuses.intervention[level as keyof typeof zhCN.statuses.intervention] ?? level;
}

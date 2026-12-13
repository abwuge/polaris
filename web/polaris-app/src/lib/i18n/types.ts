export type MessageParams = Record<string, string | number>;

export interface DynamicTemplate {
  /** English template containing `{param}` placeholders, e.g. "Step {step}: {action}" */
  template: string;
  /** Translated template using the same `{param}` placeholders */
  translation: string;
}

export interface LocalePlugin {
  /** Plugin package ID matching `plugin.json` `id`, e.g. "locale-zh-cn" */
  id: string;
  /** BCP 47 language tag, e.g. "zh-CN" */
  locale: string;
  /** Native display name shown in the language selector, e.g. "简体中文" */
  nativeName: string;
  /** Static UI translation table keyed by `MessageKey` */
  messages: Record<string, string>;
  /** Exact-match translations for dynamic server or plugin strings */
  dynamicMessages?: Record<string, string>;
  /** Safe placeholder templates for parameterized server or plugin strings */
  dynamicTemplates?: DynamicTemplate[];
}

export interface InstalledLocale {
  id: string;
  locale: string;
  nativeName: string;
  localOnly: boolean;
}

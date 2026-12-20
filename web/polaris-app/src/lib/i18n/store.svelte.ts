import { SvelteMap } from "svelte/reactivity";
import { enMessages, type MessageKey } from "./en";
import type { DynamicTemplate, InstalledLocale, LocalePlugin, MessageParams } from "./types";

const STORAGE_LOCALE = "polaris.locale";
const STORAGE_PLUGINS = "polaris.locale-plugins";
const MAX_LOCALE_BUNDLE_BYTES = 1024 * 1024;
const MAX_DYNAMIC_TEMPLATE_INPUT = 4096;

interface CompiledTemplate {
  regex: RegExp;
  names: string[];
  translation: string;
}

interface PersistedLocalePlugin {
  id: string;
  source: string;
  serverManaged: boolean;
  web_sha256?: string;
}

interface StoredEntry extends PersistedLocalePlugin {
  plugin: LocalePlugin;
  compiledTemplates: CompiledTemplate[];
}

export interface ServerPluginLike {
  web_sha256?: string;
  manifest: {
    id: string;
    kind: string;
    browser_extension: boolean;
  };
  enabled: boolean;
  incompatible?: boolean;
}

function escapeRegExp(text: string): string {
  return text.replace(/[.*+?^${}()|[\]\\]/g, "\\$&");
}

function compileDynamicTemplates(templates?: DynamicTemplate[]): CompiledTemplate[] {
  if (!Array.isArray(templates) || templates.length === 0) return [];
  const compiled: CompiledTemplate[] = [];
  for (const entry of templates) {
    if (!entry || typeof entry.template !== "string" || typeof entry.translation !== "string") {
      continue;
    }
    const names: string[] = [];
    let pattern = "^";
    let cursor = 0;
    const tokenRe = /\{([A-Za-z0-9_]+)\}/g;
    let match: RegExpExecArray | null;
    while ((match = tokenRe.exec(entry.template)) !== null) {
      pattern += escapeRegExp(entry.template.slice(cursor, match.index));
      names.push(match[1]);
      pattern += "([\\s\\S]+?)";
      cursor = match.index + match[0].length;
    }
    pattern += escapeRegExp(entry.template.slice(cursor)) + "$";
    if (names.length > 0) {
      compiled.push({ regex: new RegExp(pattern), names, translation: entry.translation });
    }
  }
  return compiled;
}

function interpolate(template: string, params?: MessageParams): string {
  if (!params) return template;
  return template.replace(/\{([A-Za-z0-9_]+)\}/g, (match, name: string) =>
    Object.hasOwn(params, name) ? String(params[name]) : match,
  );
}

function isStringRecord(value: unknown): value is Record<string, string> {
  if (!value || typeof value !== "object" || Array.isArray(value)) return false;
  for (const v of Object.values(value)) {
    if (typeof v !== "string") return false;
  }
  return true;
}

function readStoredLocale(): string | null {
  try {
    return localStorage.getItem(STORAGE_LOCALE);
  } catch {
    return null;
  }
}

function writeStoredLocale(locale: string): void {
  try {
    localStorage.setItem(STORAGE_LOCALE, locale);
  } catch {
    // Storage may be unavailable in restricted environments.
  }
}

function readStoredPlugins(): PersistedLocalePlugin[] {
  try {
    const raw: unknown = JSON.parse(localStorage.getItem(STORAGE_PLUGINS) ?? "[]");
    if (!Array.isArray(raw)) return [];
    return raw.filter(
      (item): item is PersistedLocalePlugin =>
        Boolean(item) &&
        typeof item === "object" &&
        typeof (item as PersistedLocalePlugin).id === "string" &&
        typeof (item as PersistedLocalePlugin).source === "string",
    );
  } catch {
    return [];
  }
}

function setDocumentLang(locale: string): void {
  if (typeof document !== "undefined") {
    document.documentElement.lang = locale;
  }
}

async function loadLocaleModule(source: string): Promise<LocalePlugin> {
  if (source.length > MAX_LOCALE_BUNDLE_BYTES) {
    throw new Error(t("plugins.error.bundleTooLarge"));
  }
  const url = URL.createObjectURL(new Blob([source], { type: "text/javascript" }));
  try {
    const loaded = (await import(/* @vite-ignore */ url)).default as Partial<LocalePlugin> | undefined;
    if (
      !loaded ||
      typeof loaded.id !== "string" ||
      !/^[a-z0-9-]{1,64}$/.test(loaded.id) ||
      typeof loaded.locale !== "string" ||
      !/^[A-Za-z]{2,8}(?:-[A-Za-z0-9]{1,8})*$/.test(loaded.locale) ||
      loaded.locale.toLowerCase() === "en" ||
      typeof loaded.nativeName !== "string" ||
      loaded.nativeName.trim().length === 0 ||
      loaded.nativeName.length > 64 ||
      !isStringRecord(loaded.messages) ||
      (loaded.dynamicMessages !== undefined && !isStringRecord(loaded.dynamicMessages)) ||
      (loaded.dynamicTemplates !== undefined && !Array.isArray(loaded.dynamicTemplates))
    ) {
      throw new Error(t("plugins.error.invalidLocale"));
    }
    return {
      id: loaded.id,
      locale: loaded.locale,
      nativeName: loaded.nativeName.trim(),
      messages: { ...loaded.messages },
      dynamicMessages: loaded.dynamicMessages ? { ...loaded.dynamicMessages } : undefined,
      dynamicTemplates: loaded.dynamicTemplates ? [...loaded.dynamicTemplates] : undefined,
    };
  } finally {
    URL.revokeObjectURL(url);
  }
}

class I18nStore {
  #locale = $state<string>("en");
  #entries = new SvelteMap<string, StoredEntry>();
  #syncGeneration = 0;

  readonly locale = $derived(this.#locale);

  readonly installedLocales = $derived.by((): InstalledLocale[] => {
    const seen = new Set<string>();
    const list: InstalledLocale[] = [];
    for (const entry of this.#entries.values()) {
      if (seen.has(entry.plugin.locale)) continue;
      seen.add(entry.plugin.locale);
      list.push({
        id: entry.id,
        locale: entry.plugin.locale,
        nativeName: entry.plugin.nativeName,
        localOnly: !entry.serverManaged,
      });
    }
    return list;
  });

  readonly activeEntry = $derived.by((): StoredEntry | null => {
    if (this.#locale === "en") return null;
    for (const entry of this.#entries.values()) {
      if (entry.plugin.locale === this.#locale) return entry;
    }
    return null;
  });

  #persistPlugins(): void {
    const data: PersistedLocalePlugin[] = [...this.#entries.values()].map((entry) => ({
      id: entry.id,
      source: entry.source,
      serverManaged: entry.serverManaged,
      web_sha256: entry.web_sha256,
    }));
    localStorage.setItem(STORAGE_PLUGINS, JSON.stringify(data));
  }

  #findByLocale(locale: string): StoredEntry | undefined {
    for (const entry of this.#entries.values()) {
      if (entry.plugin.locale === locale) return entry;
    }
    return undefined;
  }

  setLocale(locale: string, persist = true): void {
    const next = locale === "en" || this.#findByLocale(locale) ? locale : "en";
    this.#locale = next;
    setDocumentLang(next);
    if (persist) writeStoredLocale(next);
  }

  hasPackage(packageId: string): boolean {
    return this.#entries.has(packageId);
  }

  localOnlyPackages(): InstalledLocale[] {
    return [...this.#entries.values()]
      .filter((entry) => !entry.serverManaged)
      .map((entry) => ({
        id: entry.id,
        locale: entry.plugin.locale,
        nativeName: entry.plugin.nativeName,
        localOnly: true,
      }));
  }

  async restore(): Promise<void> {
    const saved = readStoredPlugins();
    for (const item of saved) {
      try {
        const plugin = await loadLocaleModule(item.source);
        if (plugin.id !== item.id) continue;
        this.#entries.set(plugin.id, {
          id: plugin.id,
          plugin,
          source: item.source,
          serverManaged: Boolean(item.serverManaged),
          web_sha256: item.web_sha256,
          compiledTemplates: compileDynamicTemplates(plugin.dynamicTemplates),
        });
      } catch (error) {
        console.warn("Locale plugin could not load", error);
      }
    }
    const preferred = readStoredLocale();
    if (preferred && this.#findByLocale(preferred)) {
      this.#locale = preferred;
      setDocumentLang(preferred);
    } else {
      this.#locale = "en";
      setDocumentLang("en");
    }
  }

  async install(
    source: string,
    options: { expectedPackage?: string; serverManaged?: boolean; activate?: boolean } = {},
  ): Promise<LocalePlugin> {
    const plugin = await loadLocaleModule(source);
    if (options.expectedPackage && plugin.id !== options.expectedPackage) {
      throw new Error(t("plugins.error.packageMismatch"));
    }
    const previous = this.#entries.get(plugin.id);
    const entry: StoredEntry = {
      id: plugin.id,
      plugin,
      source,
      serverManaged: Boolean(options.serverManaged),
      compiledTemplates: compileDynamicTemplates(plugin.dynamicTemplates),
    };
    this.#entries.set(plugin.id, entry);
    try {
      this.#persistPlugins();
    } catch (error) {
      if (previous) this.#entries.set(plugin.id, previous);
      else this.#entries.delete(plugin.id);
      throw error;
    }
    if (options.activate !== false) {
      this.setLocale(plugin.locale, true);
    }
    return plugin;
  }

  remove(packageId: string): void {
    const previous = this.#entries.get(packageId);
    if (!previous) return;
    this.#entries.delete(packageId);
    try {
      this.#persistPlugins();
    } catch (error) {
      this.#entries.set(packageId, previous);
      throw error;
    }
    if (this.#locale === previous.plugin.locale && !this.#findByLocale(this.#locale)) {
      this.#locale = "en";
      setDocumentLang("en");
    }
  }

  async syncServerPlugins(
    serverPlugins: ServerPluginLike[],
    fetchSource: (id: string) => Promise<string>,
  ): Promise<void> {
    const generation = ++this.#syncGeneration;
    const enabled = new Map(
      serverPlugins
        .filter((p) => !p.incompatible && p.manifest.kind === "locale" && p.manifest.browser_extension && p.enabled)
        .map((p) => [p.manifest.id, p.web_sha256] as const),
    );
    const knownServerIds = new Set(
      serverPlugins
        .filter((p) => p.manifest.kind === "locale")
        .map((p) => p.manifest.id),
    );

    let changed = false;
    for (const [id, entry] of [...this.#entries.entries()]) {
      if ((entry.serverManaged || knownServerIds.has(id)) && !enabled.has(id)) {
        this.#entries.delete(id);
        changed = true;
      }
    }

    for (const [id, web_sha256] of enabled) {
      const existing = this.#entries.get(id);
      if (web_sha256 && existing?.serverManaged && existing.web_sha256 === web_sha256) continue;
      try {
        const source = await fetchSource(id);
        if (generation !== this.#syncGeneration) return;
        if (existing?.source === source) {
          this.#entries.set(id, { ...existing, serverManaged: true, web_sha256 });
          changed = true;
          continue;
        }
        const plugin = await loadLocaleModule(source);
        if (generation !== this.#syncGeneration) return;
        if (plugin.id !== id) continue;
        this.#entries.set(id, {
          id,
          plugin,
          source,
          serverManaged: true,
          web_sha256,
          compiledTemplates: compileDynamicTemplates(plugin.dynamicTemplates),
        });
        changed = true;
      } catch (error) {
        console.warn(`Failed to sync locale plugin ${id}`, error);
      }
    }

    if (changed) {
      try {
        this.#persistPlugins();
      } catch {
        // Ignore storage errors during background sync.
      }
    }

    const storedLocale = readStoredLocale();
    if (this.#locale !== "en" && !this.#findByLocale(this.#locale)) {
      this.#locale = "en";
      setDocumentLang("en");
    } else if (storedLocale && storedLocale !== "en" && this.#findByLocale(storedLocale)) {
      this.#locale = storedLocale;
      setDocumentLang(storedLocale);
    } else if (storedLocale === null && this.#locale === "en" && enabled.size === 1) {
      const [onlyId] = enabled.keys();
      const only = this.#entries.get(onlyId);
      if (only) {
        this.#locale = only.plugin.locale;
        setDocumentLang(only.plugin.locale);
      }
    }
  }

  translate(key: MessageKey, params?: MessageParams): string {
    const entry = this.activeEntry;
    const template =
      (entry && Object.hasOwn(entry.plugin.messages, key)
        ? entry.plugin.messages[key]
        : undefined) ?? enMessages[key];
    return interpolate(template, params);
  }

  translateDynamic(text: string): string {
    if (!text) return text;
    const entry = this.activeEntry;
    if (!entry) return text;
    const exact = entry.plugin.dynamicMessages;
    if (exact && Object.hasOwn(exact, text)) {
      return exact[text];
    }
    if (text.length <= MAX_DYNAMIC_TEMPLATE_INPUT) {
      for (const compiled of entry.compiledTemplates) {
        const match = compiled.regex.exec(text);
        if (!match) continue;
        const params: MessageParams = {};
        for (let i = 0; i < compiled.names.length; i++) {
          params[compiled.names[i]] = match[i + 1];
        }
        return interpolate(compiled.translation, params);
      }
    }
    return text;
  }
}

export const i18n = new I18nStore();

export function t(key: MessageKey, params?: MessageParams): string {
  return i18n.translate(key, params);
}

export function tDynamic(text: string): string {
  return i18n.translateDynamic(text);
}

export function restoreLocalePlugins(): Promise<void> {
  return i18n.restore();
}

export function installLocalePlugin(
  source: string,
  expectedPackage?: string,
  options: { serverManaged?: boolean; activate?: boolean } = {},
): Promise<LocalePlugin> {
  return i18n.install(source, { expectedPackage, ...options });
}

export function removeLocalePlugin(packageId: string): void {
  i18n.remove(packageId);
}

export function syncServerLocalePlugins(
  serverPlugins: ServerPluginLike[],
  fetchSource: (id: string) => Promise<string>,
): Promise<void> {
  return i18n.syncServerPlugins(serverPlugins, fetchSource);
}

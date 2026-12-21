export const MAX_HIGHLIGHT_BYTES = 50_000;
export const MAX_HIGHLIGHT_LINES = 2_000;

export type HighlightTokenKind =
  | "comment"
  | "string"
  | "keyword"
  | "type"
  | "number"
  | "literal"
  | "function"
  | "attr"
  | "tag"
  | "var"
  | "operator"
  | "diff-add"
  | "diff-del"
  | "diff-hunk"
  | "diff-meta";

export interface HighlightToken {
  kind: HighlightTokenKind | null;
  text: string;
}

export type HighlightLanguage =
  | "rust"
  | "ts"
  | "svelte"
  | "python"
  | "go"
  | "shell"
  | "json"
  | "yaml"
  | "toml"
  | "sql"
  | "markup"
  | "css"
  | "c"
  | "cpp"
  | "java"
  | "swift"
  | "markdown"
  | "diff";

const LANGUAGE_ALIASES: Record<string, HighlightLanguage> = {
  rust: "rust",
  rs: "rust",
  ts: "ts",
  tsx: "ts",
  typescript: "ts",
  js: "ts",
  jsx: "ts",
  javascript: "ts",
  mjs: "ts",
  cjs: "ts",
  svelte: "svelte",
  python: "python",
  py: "python",
  go: "go",
  golang: "go",
  sh: "shell",
  bash: "shell",
  zsh: "shell",
  shell: "shell",
  json: "json",
  jsonc: "json",
  yaml: "yaml",
  yml: "yaml",
  toml: "toml",
  sql: "sql",
  html: "markup",
  xml: "markup",
  svg: "markup",
  css: "css",
  scss: "css",
  c: "c",
  h: "c",
  cpp: "cpp",
  "c++": "cpp",
  cc: "cpp",
  cxx: "cpp",
  hpp: "cpp",
  java: "java",
  swift: "swift",
  markdown: "markdown",
  md: "markdown",
  diff: "diff",
  patch: "diff",
};

export function normalizeHighlightLanguage(rawLang: string): HighlightLanguage | null {
  const key = rawLang.trim().toLowerCase();
  if (!key) return null;
  return LANGUAGE_ALIASES[key] ?? null;
}

function pushToken(
  out: HighlightToken[],
  kind: HighlightTokenKind | null,
  text: string,
): void {
  if (!text) return;
  const last = out[out.length - 1];
  if (last && last.kind === kind) {
    last.text += text;
  } else {
    out.push({ kind, text });
  }
}

function exceedsHighlightLimits(source: string): boolean {
  if (source.length > MAX_HIGHLIGHT_BYTES) return true;
  let lines = 1;
  for (let i = 0; i < source.length; i += 1) {
    if (source.charCodeAt(i) === 10) {
      lines += 1;
      if (lines > MAX_HIGHLIGHT_LINES) return true;
    }
  }
  return false;
}

function scanQuoted(source: string, start: number, quote: string, multiline = false): number {
  let i = start + 1;
  while (i < source.length) {
    const ch = source[i];
    if (ch === "\\") {
      i += 2;
      continue;
    }
    if (!multiline && ch === "\n") {
      return i;
    }
    if (ch === quote) {
      return i + 1;
    }
    i += 1;
  }
  return source.length;
}

function scanTripleQuoted(source: string, start: number, quote: string): number {
  const delim = quote + quote + quote;
  let i = start + 3;
  while (i < source.length) {
    if (source[i] === "\\") {
      i += 2;
      continue;
    }
    if (source.startsWith(delim, i)) {
      return i + 3;
    }
    i += 1;
  }
  return source.length;
}

function scanLineEnd(source: string, start: number): number {
  const nl = source.indexOf("\n", start);
  return nl === -1 ? source.length : nl;
}

function scanBlockComment(source: string, start: number, nested = false): number {
  let i = start + 2;
  let depth = 1;
  while (i < source.length) {
    if (nested && source[i] === "/" && source[i + 1] === "*") {
      depth += 1;
      i += 2;
      continue;
    }
    if (source[i] === "*" && source[i + 1] === "/") {
      depth -= 1;
      i += 2;
      if (depth === 0) return i;
      continue;
    }
    i += 1;
  }
  return source.length;
}

function isIdentStart(ch: string): boolean {
  const c = ch.charCodeAt(0);
  return (c >= 65 && c <= 90) || (c >= 97 && c <= 122) || c === 95 || c === 36;
}

function isIdentPart(ch: string): boolean {
  const c = ch.charCodeAt(0);
  return (
    (c >= 65 && c <= 90) ||
    (c >= 97 && c <= 122) ||
    (c >= 48 && c <= 57) ||
    c === 95 ||
    c === 36
  );
}

function isDigit(ch: string): boolean {
  const c = ch.charCodeAt(0);
  return c >= 48 && c <= 57;
}

function scanNumber(source: string, start: number): number {
  const rest = source.slice(start);
  const m = rest.match(
    /^(?:0[xX][0-9a-fA-F_]+|0[bB][01_]+|0[oO][0-7_]+|\d[\d_]*(?:\.[\d_]+)?(?:[eE][+-]?[\d_]+)?)(?:[a-zA-Z_][a-zA-Z0-9_]*)?/,
  );
  return m ? start + m[0].length : start + 1;
}

function isPascalCase(word: string): boolean {
  return /^[A-Z][A-Za-z0-9_]*$/.test(word) && /[a-z]/.test(word);
}

interface CLikeSpec {
  keywords: Set<string>;
  literals: Set<string>;
  types: Set<string>;
  hashComments?: boolean;
  nestedBlockComments?: boolean;
  backtickStrings?: boolean;
  tripleQuotes?: boolean;
  rustMode?: boolean;
  pythonMode?: boolean;
  preprocessor?: boolean;
  decorators?: boolean;
  dollarIdent?: boolean;
}

const RUST_SPEC: CLikeSpec = {
  keywords: new Set([
    "as", "async", "await", "break", "const", "continue", "crate", "dyn", "else",
    "enum", "extern", "fn", "for", "if", "impl", "in", "let", "loop", "match",
    "mod", "move", "mut", "pub", "ref", "return", "self", "Self", "static",
    "struct", "super", "trait", "type", "unsafe", "use", "where", "while", "yield",
  ]),
  literals: new Set(["true", "false", "Some", "None", "Ok", "Err"]),
  types: new Set([
    "bool", "char", "str", "i8", "i16", "i32", "i64", "i128", "isize",
    "u8", "u16", "u32", "u64", "u128", "usize", "f32", "f64",
    "String", "Vec", "Option", "Result", "Box", "Arc", "Rc", "Cell", "RefCell",
    "HashMap", "HashSet", "BTreeMap", "BTreeSet", "Path", "PathBuf", "Pin", "Future",
  ]),
  nestedBlockComments: true,
  rustMode: true,
};

const TS_SPEC: CLikeSpec = {
  keywords: new Set([
    "as", "async", "await", "break", "case", "catch", "class", "const", "continue",
    "debugger", "declare", "default", "delete", "do", "else", "enum", "export",
    "extends", "finally", "for", "from", "function", "get", "if", "implements",
    "import", "in", "infer", "instanceof", "interface", "is", "keyof", "let",
    "namespace", "new", "of", "override", "private", "protected", "public",
    "readonly", "return", "satisfies", "set", "static", "super", "switch", "this",
    "throw", "try", "type", "typeof", "var", "void", "while", "with", "yield",
  ]),
  literals: new Set(["true", "false", "null", "undefined", "NaN", "Infinity"]),
  types: new Set([
    "any", "bigint", "boolean", "never", "number", "object", "string", "symbol",
    "unknown", "Promise", "Record", "Partial", "Required", "Readonly", "Map",
    "Set", "Array", "Error", "HTMLElement", "Element", "Node", "Document",
  ]),
  backtickStrings: true,
  decorators: true,
  dollarIdent: true,
};

const PYTHON_SPEC: CLikeSpec = {
  keywords: new Set([
    "and", "as", "assert", "async", "await", "break", "case", "class", "continue",
    "def", "del", "elif", "else", "except", "finally", "for", "from", "global",
    "if", "import", "in", "is", "lambda", "match", "nonlocal", "not", "or",
    "pass", "raise", "return", "try", "while", "with", "yield",
  ]),
  literals: new Set(["True", "False", "None", "self", "cls"]),
  types: new Set([
    "int", "float", "str", "bool", "bytes", "bytearray", "list", "dict", "set",
    "frozenset", "tuple", "object", "type", "Any", "Optional", "Union",
    "Sequence", "Mapping", "Callable", "Iterable", "Iterator",
  ]),
  hashComments: true,
  tripleQuotes: true,
  pythonMode: true,
  decorators: true,
};

const GO_SPEC: CLikeSpec = {
  keywords: new Set([
    "break", "case", "chan", "const", "continue", "default", "defer", "else",
    "fallthrough", "for", "func", "go", "goto", "if", "import", "interface",
    "map", "package", "range", "return", "select", "struct", "switch", "type", "var",
  ]),
  literals: new Set(["true", "false", "nil", "iota"]),
  types: new Set([
    "any", "bool", "byte", "comparable", "complex64", "complex128", "error",
    "float32", "float64", "int", "int8", "int16", "int32", "int64", "rune",
    "string", "uint", "uint8", "uint16", "uint32", "uint64", "uintptr",
  ]),
  backtickStrings: true,
};

const C_SPEC: CLikeSpec = {
  keywords: new Set([
    "auto", "break", "case", "const", "continue", "default", "do", "else", "enum",
    "extern", "for", "goto", "if", "inline", "register", "restrict", "return",
    "sizeof", "static", "struct", "switch", "typedef", "union", "volatile", "while",
  ]),
  literals: new Set(["true", "false", "NULL"]),
  types: new Set([
    "void", "char", "short", "int", "long", "float", "double", "signed", "unsigned",
    "bool", "size_t", "ssize_t", "uint8_t", "uint16_t", "uint32_t", "uint64_t",
    "int8_t", "int16_t", "int32_t", "int64_t", "FILE",
  ]),
  preprocessor: true,
};

const CPP_SPEC: CLikeSpec = {
  keywords: new Set([
    ...C_SPEC.keywords,
    "alignas", "alignof", "and", "asm", "catch", "class", "co_await", "co_return",
    "co_yield", "concept", "consteval", "constexpr", "constinit", "decltype",
    "delete", "explicit", "export", "final", "friend", "mutable", "namespace",
    "new", "noexcept", "nullptr", "operator", "override", "private", "protected",
    "public", "requires", "static_assert", "static_cast", "dynamic_cast",
    "reinterpret_cast", "const_cast", "template", "this", "throw", "try",
    "typename", "using", "virtual",
  ]),
  literals: new Set(["true", "false", "nullptr", "NULL"]),
  types: new Set([
    ...C_SPEC.types,
    "string", "string_view", "vector", "map", "unordered_map", "set", "optional",
    "variant", "unique_ptr", "shared_ptr", "span", "pair", "tuple", "auto",
  ]),
  preprocessor: true,
};

const JAVA_SPEC: CLikeSpec = {
  keywords: new Set([
    "abstract", "assert", "break", "case", "catch", "class", "const", "continue",
    "default", "do", "else", "enum", "extends", "final", "finally", "for", "if",
    "implements", "import", "instanceof", "interface", "native", "new", "package",
    "private", "protected", "public", "record", "return", "sealed", "static",
    "super", "switch", "synchronized", "this", "throw", "throws", "transient",
    "try", "var", "volatile", "while", "yield",
  ]),
  literals: new Set(["true", "false", "null"]),
  types: new Set([
    "boolean", "byte", "char", "double", "float", "int", "long", "short", "void",
    "String", "Object", "Integer", "Long", "Double", "Boolean", "List", "Map",
    "Set", "Optional", "Stream", "CompletableFuture",
  ]),
  tripleQuotes: true,
  decorators: true,
};

const SWIFT_SPEC: CLikeSpec = {
  keywords: new Set([
    "actor", "as", "async", "await", "break", "case", "catch", "class", "continue",
    "default", "defer", "deinit", "do", "else", "enum", "extension", "fallthrough",
    "fileprivate", "for", "func", "guard", "if", "import", "in", "init", "inout",
    "internal", "is", "let", "mutating", "nonisolated", "open", "operator",
    "override", "private", "protocol", "public", "repeat", "rethrows", "return",
    "self", "Self", "some", "static", "struct", "subscript", "super", "switch",
    "throw", "throws", "try", "typealias", "var", "where", "while",
  ]),
  literals: new Set(["true", "false", "nil"]),
  types: new Set([
    "Any", "AnyObject", "Bool", "Character", "Double", "Float", "Int", "Int8",
    "Int16", "Int32", "Int64", "UInt", "String", "Substring", "Void", "Array",
    "Dictionary", "Set", "Optional", "Result", "Error", "Task", "URL", "Data",
  ]),
  nestedBlockComments: true,
  tripleQuotes: true,
  decorators: true,
  preprocessor: true,
};

function tokenizeCLike(source: string, spec: CLikeSpec): HighlightToken[] {
  const tokens: HighlightToken[] = [];
  let i = 0;
  const len = source.length;

  while (i < len) {
    const ch = source[i];
    const next = source[i + 1] ?? "";

    // Whitespace
    if (ch === " " || ch === "\t" || ch === "\r" || ch === "\n") {
      let end = i + 1;
      while (
        end < len &&
        (source[end] === " " || source[end] === "\t" || source[end] === "\r" || source[end] === "\n")
      ) {
        end += 1;
      }
      pushToken(tokens, null, source.slice(i, end));
      i = end;
      continue;
    }

    // Comments
    if (spec.hashComments && ch === "#") {
      const end = scanLineEnd(source, i);
      pushToken(tokens, "comment", source.slice(i, end));
      i = end;
      continue;
    }
    if (!spec.pythonMode && ch === "/" && next === "/") {
      const end = scanLineEnd(source, i);
      pushToken(tokens, "comment", source.slice(i, end));
      i = end;
      continue;
    }
    if (!spec.pythonMode && ch === "/" && next === "*") {
      const end = scanBlockComment(source, i, Boolean(spec.nestedBlockComments));
      pushToken(tokens, "comment", source.slice(i, end));
      i = end;
      continue;
    }

    // Rust attributes #[...] / #![...]
    if (spec.rustMode && ch === "#" && (next === "[" || (next === "!" && source[i + 2] === "["))) {
      let end = next === "!" ? i + 3 : i + 2;
      let depth = 1;
      while (end < len && depth > 0) {
        if (source[end] === "[") depth += 1;
        else if (source[end] === "]") depth -= 1;
        end += 1;
      }
      pushToken(tokens, "attr", source.slice(i, end));
      i = end;
      continue;
    }

    // Preprocessor directives (#include, #define, #if, ...)
    if (spec.preprocessor && ch === "#") {
      const m = source.slice(i).match(/^#[ \t]*[a-zA-Z_][a-zA-Z0-9_]*/);
      if (m) {
        pushToken(tokens, "attr", m[0]);
        i += m[0].length;
        continue;
      }
    }

    // Decorators / annotations (@decorator)
    if (spec.decorators && ch === "@" && next && isIdentStart(next)) {
      const m = source.slice(i).match(/^@[A-Za-z_][A-Za-z0-9_.]*/);
      if (m) {
        pushToken(tokens, "attr", m[0]);
        i += m[0].length;
        continue;
      }
    }

    // Rust raw strings r#"..."# / br#"..."#
    if (spec.rustMode && (ch === "r" || ch === "b" || ch === "c")) {
      const rawMatch = source.slice(i).match(/^(?:b?r)(#*)(")/);
      if (rawMatch) {
        const hashes = rawMatch[1];
        const closeSeq = `"${hashes}`;
        const bodyStart = i + rawMatch[0].length;
        const closeIdx = source.indexOf(closeSeq, bodyStart);
        const end = closeIdx === -1 ? len : closeIdx + closeSeq.length;
        pushToken(tokens, "string", source.slice(i, end));
        i = end;
        continue;
      }
      if ((ch === "b" || ch === "c") && next === '"') {
        const end = scanQuoted(source, i + 1, '"', true);
        pushToken(tokens, "string", source.slice(i, end));
        i = end;
        continue;
      }
    }

    // Python prefixed strings f"...", r"...", b"...", u"..."
    if (spec.pythonMode && /[fFrRbBuU]/.test(ch)) {
      const pref = source.slice(i).match(/^[fFrRbBuU]{1,2}(?=["'])/);
      if (pref) {
        const qIdx = i + pref[0].length;
        const q = source[qIdx];
        const end =
          source.startsWith(q + q + q, qIdx)
            ? scanTripleQuoted(source, qIdx, q)
            : scanQuoted(source, qIdx, q, false);
        pushToken(tokens, "string", source.slice(i, end));
        i = end;
        continue;
      }
    }

    // Triple-quoted strings
    if (spec.tripleQuotes && (ch === '"' || ch === "'") && source.startsWith(ch + ch + ch, i)) {
      const end = scanTripleQuoted(source, i, ch);
      pushToken(tokens, "string", source.slice(i, end));
      i = end;
      continue;
    }

    // Rust char literal vs lifetime ('a / 'static vs 'x' / '\n')
    if (spec.rustMode && ch === "'") {
      const charMatch = source.slice(i).match(/^'(?:\\(?:x[0-9a-fA-F]{2}|u\{[0-9a-fA-F_]+\}|.)|[^'\\\n])'/);
      if (charMatch) {
        pushToken(tokens, "string", charMatch[0]);
        i += charMatch[0].length;
        continue;
      }
      const lifeMatch = source.slice(i).match(/^'[A-Za-z_][A-Za-z0-9_]*/);
      if (lifeMatch) {
        pushToken(tokens, "attr", lifeMatch[0]);
        i += lifeMatch[0].length;
        continue;
      }
    }

    // Quoted strings
    if (ch === '"' || ch === "'") {
      const end = scanQuoted(source, i, ch, Boolean(spec.rustMode));
      pushToken(tokens, "string", source.slice(i, end));
      i = end;
      continue;
    }
    if (spec.backtickStrings && ch === "`") {
      const end = scanQuoted(source, i, "`", true);
      pushToken(tokens, "string", source.slice(i, end));
      i = end;
      continue;
    }

    // Numbers
    if (isDigit(ch) || (ch === "." && next && isDigit(next))) {
      const end = scanNumber(source, i);
      pushToken(tokens, "number", source.slice(i, end));
      i = end;
      continue;
    }

    // Identifiers, keywords, types, functions, macros
    if (isIdentStart(ch) && (ch !== "$" || spec.dollarIdent)) {
      let end = i + 1;
      while (end < len && isIdentPart(source[end]) && (source[end] !== "$" || spec.dollarIdent)) {
        end += 1;
      }
      const word = source.slice(i, end);

      // Rust macro invocation `foo!`
      if (spec.rustMode && source[end] === "!" && source[end + 1] !== "=") {
        pushToken(tokens, "function", source.slice(i, end + 1));
        i = end + 1;
        continue;
      }

      if (spec.keywords.has(word)) {
        pushToken(tokens, "keyword", word);
      } else if (spec.literals.has(word)) {
        pushToken(tokens, "literal", word);
      } else if (spec.types.has(word) || isPascalCase(word)) {
        pushToken(tokens, "type", word);
      } else {
        // Look ahead for `(` to mark function/method calls
        let look = end;
        while (look < len && (source[look] === " " || source[look] === "\t")) look += 1;
        if (source[look] === "(") {
          pushToken(tokens, "function", word);
        } else {
          pushToken(tokens, null, word);
        }
      }
      i = end;
      continue;
    }

    // Multi-char operators
    const opMatch = source
      .slice(i)
      .match(/^(?:===|!==|=>|->|::|\.\.\.|\.\.=|\.\.|&&|\|\||<<|>>|<=|>=|==|!=|\+=|-=|\*=|\/=|\?\?|\?\.|\|>)/);
    if (opMatch) {
      pushToken(tokens, "operator", opMatch[0]);
      i += opMatch[0].length;
      continue;
    }

    if ("+-*/%=&|<>!~^?:".includes(ch)) {
      pushToken(tokens, "operator", ch);
      i += 1;
      continue;
    }

    pushToken(tokens, null, ch);
    i += 1;
  }

  return tokens;
}

const SHELL_KEYWORDS = new Set([
  "if", "then", "else", "elif", "fi", "for", "in", "do", "done", "while",
  "until", "case", "esac", "function", "select", "time", "local", "export",
  "readonly", "declare", "typeset", "unset", "return", "exit", "break",
  "continue", "shift", "source", "eval", "exec", "trap", "set",
]);

const SHELL_BUILTINS = new Set([
  "cd", "echo", "printf", "pwd", "test", "cat", "grep", "rg", "sed", "awk",
  "find", "xargs", "curl", "git", "cargo", "npm", "npx", "node", "python",
  "python3", "bash", "sh", "zsh", "mkdir", "rm", "cp", "mv", "ls", "chmod",
  "chown", "sudo", "docker", "kubectl", "make", "tar", "unzip", "jq",
]);

function tokenizeShell(source: string): HighlightToken[] {
  const tokens: HighlightToken[] = [];
  let i = 0;
  const len = source.length;
  let atWordStart = true;

  while (i < len) {
    const ch = source[i];

    if (ch === " " || ch === "\t" || ch === "\r" || ch === "\n") {
      let end = i + 1;
      while (
        end < len &&
        (source[end] === " " || source[end] === "\t" || source[end] === "\r" || source[end] === "\n")
      ) {
        end += 1;
      }
      pushToken(tokens, null, source.slice(i, end));
      atWordStart = true;
      i = end;
      continue;
    }

    // Comment at word start
    if (ch === "#" && atWordStart) {
      const end = scanLineEnd(source, i);
      pushToken(tokens, "comment", source.slice(i, end));
      atWordStart = false;
      i = end;
      continue;
    }

    // Strings
    if (ch === "'" || ch === '"' || ch === "`") {
      const end = ch === "'" ? (() => {
        const close = source.indexOf("'", i + 1);
        return close === -1 ? len : close + 1;
      })() : scanQuoted(source, i, ch, true);
      pushToken(tokens, "string", source.slice(i, end));
      atWordStart = false;
      i = end;
      continue;
    }

    // Variables $VAR, ${VAR}, $1, $?
    if (ch === "$") {
      const m = source.slice(i).match(/^\$(?:\{[^}\n]+\}|\([^)\n]+\)|[A-Za-z_][A-Za-z0-9_]*|[0-9?*@$#-])/);
      if (m) {
        pushToken(tokens, "var", m[0]);
        atWordStart = false;
        i += m[0].length;
        continue;
      }
    }

    // Operators
    const opMatch = source.slice(i).match(/^(?:2>&1|&&|\|\||>>|<<|[|;&<>])/);
    if (opMatch) {
      pushToken(tokens, "operator", opMatch[0]);
      atWordStart = true;
      i += opMatch[0].length;
      continue;
    }

    // Flags (--flag, -f)
    if (atWordStart && ch === "-") {
      const flagMatch = source.slice(i).match(/^--?[A-Za-z0-9][A-Za-z0-9_-]*/);
      if (flagMatch) {
        pushToken(tokens, "attr", flagMatch[0]);
        atWordStart = false;
        i += flagMatch[0].length;
        continue;
      }
    }

    // Env assignment VAR=
    if (atWordStart) {
      const assign = source.slice(i).match(/^([A-Za-z_][A-Za-z0-9_]*)(=)/);
      if (assign) {
        pushToken(tokens, "var", assign[1]);
        pushToken(tokens, "operator", assign[2]);
        atWordStart = false;
        i += assign[0].length;
        continue;
      }
    }

    // Words
    if (isIdentStart(ch) && ch !== "$") {
      const wordMatch = source.slice(i).match(/^[A-Za-z0-9_./:-]+/);
      if (wordMatch) {
        const word = wordMatch[0];
        if (atWordStart && SHELL_KEYWORDS.has(word)) {
          pushToken(tokens, "keyword", word);
        } else if (atWordStart && SHELL_BUILTINS.has(word)) {
          pushToken(tokens, "function", word);
        } else {
          pushToken(tokens, null, word);
        }
        atWordStart = false;
        i += word.length;
        continue;
      }
    }

    pushToken(tokens, null, ch);
    atWordStart = false;
    i += 1;
  }

  return tokens;
}

function tokenizeJson(source: string): HighlightToken[] {
  const tokens: HighlightToken[] = [];
  let i = 0;
  const len = source.length;

  while (i < len) {
    const ch = source[i];
    const next = source[i + 1] ?? "";

    if (ch === "/" && next === "/") {
      const end = scanLineEnd(source, i);
      pushToken(tokens, "comment", source.slice(i, end));
      i = end;
      continue;
    }
    if (ch === "/" && next === "*") {
      const end = scanBlockComment(source, i, false);
      pushToken(tokens, "comment", source.slice(i, end));
      i = end;
      continue;
    }

    if (ch === '"') {
      const end = scanQuoted(source, i, '"', false);
      let look = end;
      while (look < len && (source[look] === " " || source[look] === "\t")) look += 1;
      pushToken(tokens, source[look] === ":" ? "attr" : "string", source.slice(i, end));
      i = end;
      continue;
    }

    if (ch === "-" || isDigit(ch)) {
      const numMatch = source.slice(i).match(/^-?(?:0|[1-9]\d*)(?:\.\d+)?(?:[eE][+-]?\d+)?/);
      if (numMatch) {
        pushToken(tokens, "number", numMatch[0]);
        i += numMatch[0].length;
        continue;
      }
    }

    const litMatch = source.slice(i).match(/^(?:true|false|null)\b/);
    if (litMatch) {
      pushToken(tokens, "literal", litMatch[0]);
      i += litMatch[0].length;
      continue;
    }

    if (ch === ":" || ch === ",") {
      pushToken(tokens, "operator", ch);
      i += 1;
      continue;
    }

    pushToken(tokens, null, ch);
    i += 1;
  }

  return tokens;
}

function splitLinesPreservingNewlines(source: string): Array<{ content: string; eol: string }> {
  const result: Array<{ content: string; eol: string }> = [];
  let start = 0;
  for (let i = 0; i < source.length; i += 1) {
    if (source[i] === "\n") {
      const hasCr = i > start && source[i - 1] === "\r";
      const contentEnd = hasCr ? i - 1 : i;
      result.push({
        content: source.slice(start, contentEnd),
        eol: hasCr ? "\r\n" : "\n",
      });
      start = i + 1;
    }
  }
  if (start < source.length) {
    result.push({ content: source.slice(start), eol: "" });
  }
  return result;
}

function tokenizeYamlValue(value: string, out: HighlightToken[]): void {
  let i = 0;
  const len = value.length;
  while (i < len) {
    const ch = value[i];
    if (ch === " " || ch === "\t") {
      let end = i + 1;
      while (end < len && (value[end] === " " || value[end] === "\t")) end += 1;
      pushToken(out, null, value.slice(i, end));
      i = end;
      continue;
    }
    if (ch === "#" && (i === 0 || value[i - 1] === " " || value[i - 1] === "\t")) {
      pushToken(out, "comment", value.slice(i));
      return;
    }
    if (ch === '"' || ch === "'") {
      const end = scanQuoted(value, i, ch, false);
      pushToken(out, "string", value.slice(i, end));
      i = end;
      continue;
    }
    if (ch === "&" || ch === "*" || (ch === "!" && value[i + 1] === "!")) {
      const m = value.slice(i).match(/^(?:&|\*|!!)[A-Za-z0-9_.-]+/);
      if (m) {
        pushToken(out, "var", m[0]);
        i += m[0].length;
        continue;
      }
    }
    if (i === 0 || value[i - 1] === " " || value[i - 1] === "\t" || value[i - 1] === "[" || value[i - 1] === ",") {
      const lit = value.slice(i).match(/^(?:true|false|null|yes|no|on|off|~)(?=$|[\s,\]}])/i);
      if (lit) {
        pushToken(out, "literal", lit[0]);
        i += lit[0].length;
        continue;
      }
      const num = value.slice(i).match(/^-?(?:0x[0-9a-fA-F]+|\d+(?:\.\d+)?(?:[eE][+-]?\d+)?)(?=$|[\s,\]}])/);
      if (num) {
        pushToken(out, "number", num[0]);
        i += num[0].length;
        continue;
      }
    }
    pushToken(out, null, ch);
    i += 1;
  }
}

function tokenizeYaml(source: string): HighlightToken[] {
  const tokens: HighlightToken[] = [];
  for (const { content, eol } of splitLinesPreservingNewlines(source)) {
    if (/^\s*#/.test(content)) {
      pushToken(tokens, "comment", content);
    } else if (/^(?:---|\.\.\.)\s*$/.test(content)) {
      pushToken(tokens, "keyword", content);
    } else {
      const keyMatch = content.match(/^(\s*)(?:(-)(\s+))?([^:\n#][^:\n]*?)(:)(\s.*|$)/);
      if (keyMatch) {
        const [, indent, dash, dashSpace, key, colon, rest] = keyMatch;
        pushToken(tokens, null, indent);
        if (dash) {
          pushToken(tokens, "operator", dash);
          pushToken(tokens, null, dashSpace ?? "");
        }
        pushToken(tokens, "attr", key);
        pushToken(tokens, "operator", colon);
        tokenizeYamlValue(rest, tokens);
      } else {
        const listMatch = content.match(/^(\s*)(-)(\s+)(.*)$/);
        if (listMatch) {
          pushToken(tokens, null, listMatch[1]);
          pushToken(tokens, "operator", listMatch[2]);
          pushToken(tokens, null, listMatch[3]);
          tokenizeYamlValue(listMatch[4], tokens);
        } else {
          tokenizeYamlValue(content, tokens);
        }
      }
    }
    pushToken(tokens, null, eol);
  }
  return tokens;
}

function tokenizeToml(source: string): HighlightToken[] {
  const tokens: HighlightToken[] = [];
  let i = 0;
  const len = source.length;
  let atLineStart = true;

  while (i < len) {
    const ch = source[i];

    if (ch === "\n") {
      pushToken(tokens, null, "\n");
      atLineStart = true;
      i += 1;
      continue;
    }
    if (ch === " " || ch === "\t" || ch === "\r") {
      pushToken(tokens, null, ch);
      i += 1;
      continue;
    }
    if (ch === "#") {
      const end = scanLineEnd(source, i);
      pushToken(tokens, "comment", source.slice(i, end));
      atLineStart = false;
      i = end;
      continue;
    }
    if (atLineStart && ch === "[") {
      const m = source.slice(i).match(/^\[\[?[^\]\n]+\]\]?/);
      if (m) {
        pushToken(tokens, "tag", m[0]);
        atLineStart = false;
        i += m[0].length;
        continue;
      }
    }
    if (atLineStart) {
      const keyMatch = source.slice(i).match(/^([A-Za-z0-9_.-]+|"[^"\n]+"|'[^'\n]+')(\s*)(=)/);
      if (keyMatch) {
        pushToken(tokens, "attr", keyMatch[1]);
        pushToken(tokens, null, keyMatch[2]);
        pushToken(tokens, "operator", keyMatch[3]);
        atLineStart = false;
        i += keyMatch[0].length;
        continue;
      }
    }
    if ((ch === '"' || ch === "'") && source.startsWith(ch + ch + ch, i)) {
      const end = scanTripleQuoted(source, i, ch);
      pushToken(tokens, "string", source.slice(i, end));
      atLineStart = false;
      i = end;
      continue;
    }
    if (ch === '"' || ch === "'") {
      const end = scanQuoted(source, i, ch, false);
      pushToken(tokens, "string", source.slice(i, end));
      atLineStart = false;
      i = end;
      continue;
    }
    const lit = source.slice(i).match(/^(?:true|false)\b/);
    if (lit) {
      pushToken(tokens, "literal", lit[0]);
      atLineStart = false;
      i += lit[0].length;
      continue;
    }
    const dateOrNum = source
      .slice(i)
      .match(/^(?:\d{4}-\d{2}-\d{2}(?:[T ]\d{2}:\d{2}:\d{2}(?:\.\d+)?(?:Z|[+-]\d{2}:\d{2})?)?|[+-]?(?:0x[0-9a-fA-F_]+|0o[0-7_]+|0b[01_]+|\d[\d_]*(?:\.[\d_]+)?(?:[eE][+-]?[\d_]+)?))/);
    if (dateOrNum) {
      pushToken(tokens, "number", dateOrNum[0]);
      atLineStart = false;
      i += dateOrNum[0].length;
      continue;
    }

    pushToken(tokens, null, ch);
    atLineStart = false;
    i += 1;
  }

  return tokens;
}

const SQL_KEYWORDS = new Set([
  "SELECT", "FROM", "WHERE", "JOIN", "INNER", "LEFT", "RIGHT", "OUTER", "FULL",
  "CROSS", "ON", "AS", "AND", "OR", "NOT", "IN", "IS", "LIKE", "ILIKE", "BETWEEN",
  "EXISTS", "GROUP", "BY", "ORDER", "ASC", "DESC", "HAVING", "LIMIT", "OFFSET",
  "INSERT", "INTO", "VALUES", "UPDATE", "SET", "DELETE", "CREATE", "ALTER",
  "DROP", "TABLE", "INDEX", "VIEW", "VIRTUAL", "USING", "TRIGGER", "BEGIN",
  "END", "COMMIT", "ROLLBACK", "TRANSACTION", "PRIMARY", "KEY", "FOREIGN",
  "REFERENCES", "UNIQUE", "CHECK", "DEFAULT", "CONSTRAINT", "CASCADE", "IF",
  "CASE", "WHEN", "THEN", "ELSE", "UNION", "ALL", "DISTINCT", "WITH",
  "RECURSIVE", "RETURNING", "CONFLICT", "DO", "NOTHING", "PRAGMA", "EXPLAIN",
  "REPLACE", "TEMP", "TEMPORARY", "WITHOUT", "ROWID", "AUTOINCREMENT",
]);

const SQL_TYPES = new Set([
  "INT", "INTEGER", "BIGINT", "SMALLINT", "TINYINT", "REAL", "FLOAT", "DOUBLE",
  "NUMERIC", "DECIMAL", "TEXT", "VARCHAR", "CHAR", "BLOB", "BOOLEAN", "BOOL",
  "DATE", "TIME", "TIMESTAMP", "DATETIME", "JSON", "JSONB", "UUID",
]);

const SQL_LITERALS = new Set(["NULL", "TRUE", "FALSE"]);

function tokenizeSql(source: string): HighlightToken[] {
  const tokens: HighlightToken[] = [];
  let i = 0;
  const len = source.length;

  while (i < len) {
    const ch = source[i];
    const next = source[i + 1] ?? "";

    if (ch === "-" && next === "-") {
      const end = scanLineEnd(source, i);
      pushToken(tokens, "comment", source.slice(i, end));
      i = end;
      continue;
    }
    if (ch === "/" && next === "*") {
      const end = scanBlockComment(source, i, false);
      pushToken(tokens, "comment", source.slice(i, end));
      i = end;
      continue;
    }
    if (ch === "'") {
      let end = i + 1;
      while (end < len) {
        if (source[end] === "'" && source[end + 1] === "'") {
          end += 2;
          continue;
        }
        if (source[end] === "'") {
          end += 1;
          break;
        }
        end += 1;
      }
      pushToken(tokens, "string", source.slice(i, end));
      i = end;
      continue;
    }
    if (ch === '"' || ch === "`") {
      const end = scanQuoted(source, i, ch, false);
      pushToken(tokens, "attr", source.slice(i, end));
      i = end;
      continue;
    }
    if (isDigit(ch)) {
      const end = scanNumber(source, i);
      pushToken(tokens, "number", source.slice(i, end));
      i = end;
      continue;
    }
    if (isIdentStart(ch) && ch !== "$") {
      let end = i + 1;
      while (end < len && isIdentPart(source[end]) && source[end] !== "$") end += 1;
      const word = source.slice(i, end);
      const upper = word.toUpperCase();
      if (SQL_KEYWORDS.has(upper)) {
        pushToken(tokens, "keyword", word);
      } else if (SQL_LITERALS.has(upper)) {
        pushToken(tokens, "literal", word);
      } else if (SQL_TYPES.has(upper)) {
        pushToken(tokens, "type", word);
      } else if (source[end] === "(") {
        pushToken(tokens, "function", word);
      } else {
        pushToken(tokens, null, word);
      }
      i = end;
      continue;
    }
    const opMatch = source.slice(i).match(/^(?:<>|!=|<=|>=|\|\||[=<>+\-*/%])/);
    if (opMatch) {
      pushToken(tokens, "operator", opMatch[0]);
      i += opMatch[0].length;
      continue;
    }
    pushToken(tokens, null, ch);
    i += 1;
  }

  return tokens;
}

function tokenizeCss(source: string): HighlightToken[] {
  const tokens: HighlightToken[] = [];
  let i = 0;
  const len = source.length;

  while (i < len) {
    const ch = source[i];
    const next = source[i + 1] ?? "";

    if (ch === "/" && next === "*") {
      const end = scanBlockComment(source, i, false);
      pushToken(tokens, "comment", source.slice(i, end));
      i = end;
      continue;
    }
    if (ch === "/" && next === "/") {
      const end = scanLineEnd(source, i);
      pushToken(tokens, "comment", source.slice(i, end));
      i = end;
      continue;
    }
    if (ch === '"' || ch === "'") {
      const end = scanQuoted(source, i, ch, false);
      pushToken(tokens, "string", source.slice(i, end));
      i = end;
      continue;
    }
    if (ch === "@") {
      const m = source.slice(i).match(/^@[A-Za-z_-][A-Za-z0-9_-]*/);
      if (m) {
        pushToken(tokens, "keyword", m[0]);
        i += m[0].length;
        continue;
      }
    }
    if ((ch === "-" && next === "-") || ch === "$") {
      const m = source.slice(i).match(/^(?:--|\$)[A-Za-z0-9_-]+/);
      if (m) {
        pushToken(tokens, "var", m[0]);
        i += m[0].length;
        continue;
      }
    }
    if (ch === "#") {
      const hex = source.slice(i).match(/^#[0-9a-fA-F]{3,8}\b/);
      if (hex) {
        pushToken(tokens, "number", hex[0]);
        i += hex[0].length;
        continue;
      }
      const idSel = source.slice(i).match(/^#[A-Za-z_-][A-Za-z0-9_-]*/);
      if (idSel) {
        pushToken(tokens, "tag", idSel[0]);
        i += idSel[0].length;
        continue;
      }
    }
    if (ch === "." && next && /[A-Za-z_-]/.test(next)) {
      const cls = source.slice(i).match(/^\.[A-Za-z_-][A-Za-z0-9_-]*/);
      if (cls) {
        pushToken(tokens, "tag", cls[0]);
        i += cls[0].length;
        continue;
      }
    }
    if (isDigit(ch) || (ch === "." && next && isDigit(next))) {
      const num = source.slice(i).match(/^\d*(?:\.\d+)?(?:%|px|rem|em|vh|vw|vmin|vmax|ch|ex|s|ms|deg|rad|turn|fr)?/);
      if (num && num[0]) {
        pushToken(tokens, "number", num[0]);
        i += num[0].length;
        continue;
      }
    }
    if (/[A-Za-z_-]/.test(ch)) {
      const m = source.slice(i).match(/^[A-Za-z_-][A-Za-z0-9_-]*/);
      if (m) {
        const word = m[0];
        const after = source[i + word.length];
        if (after === "(") {
          pushToken(tokens, "function", word);
        } else if (after === ":") {
          pushToken(tokens, "attr", word);
        } else {
          pushToken(tokens, null, word);
        }
        i += word.length;
        continue;
      }
    }

    pushToken(tokens, null, ch);
    i += 1;
  }

  return tokens;
}

function tokenizeTagBody(tagChunk: string, out: HighlightToken[]): void {
  let i = 0;
  const len = tagChunk.length;

  const open = tagChunk.match(/^<\/?/);
  if (open) {
    pushToken(out, "operator", open[0]);
    i += open[0].length;
  }

  const name = tagChunk.slice(i).match(/^[A-Za-z_][A-Za-z0-9_.:-]*/);
  if (name) {
    pushToken(out, "tag", name[0]);
    i += name[0].length;
  }

  while (i < len) {
    const ch = tagChunk[i];
    if (ch === "/" && tagChunk[i + 1] === ">") {
      pushToken(out, "operator", "/>");
      i += 2;
      continue;
    }
    if (ch === ">") {
      pushToken(out, "operator", ">");
      i += 1;
      continue;
    }
    if (ch === '"' || ch === "'") {
      const end = scanQuoted(tagChunk, i, ch, true);
      pushToken(out, "string", tagChunk.slice(i, end));
      i = end;
      continue;
    }
    if (ch === "=") {
      pushToken(out, "operator", "=");
      i += 1;
      continue;
    }
    if (/[A-Za-z_:@]/.test(ch)) {
      const attr = tagChunk.slice(i).match(/^[A-Za-z_:@][A-Za-z0-9_.:|-]*/);
      if (attr) {
        pushToken(out, "attr", attr[0]);
        i += attr[0].length;
        continue;
      }
    }
    pushToken(out, null, ch);
    i += 1;
  }
}

function tokenizeMarkup(source: string, svelteMode: boolean): HighlightToken[] {
  const tokens: HighlightToken[] = [];
  let i = 0;
  const len = source.length;

  while (i < len) {
    // HTML comment
    if (source.startsWith("<!--", i)) {
      const close = source.indexOf("-->", i + 4);
      const end = close === -1 ? len : close + 3;
      pushToken(tokens, "comment", source.slice(i, end));
      i = end;
      continue;
    }

    // Doctype / CDATA
    if (source.startsWith("<!", i)) {
      const close = source.indexOf(">", i + 2);
      const end = close === -1 ? len : close + 1;
      pushToken(tokens, "attr", source.slice(i, end));
      i = end;
      continue;
    }

    // Svelte block tags {#if ...}, {:else}, {/if}, {@html ...}
    if (svelteMode && source[i] === "{" && (source[i + 1] === "#" || source[i + 1] === ":" || source[i + 1] === "/" || source[i + 1] === "@")) {
      const block = source.slice(i).match(/^\{[#:\/@][a-zA-Z]+/);
      if (block) {
        pushToken(tokens, "keyword", block[0]);
        i += block[0].length;
        continue;
      }
    }

    // Tag
    if (source[i] === "<" && (source[i + 1] === "/" || /[A-Za-z_]/.test(source[i + 1] ?? ""))) {
      // Find closing > respecting quotes
      let end = i + 1;
      while (end < len) {
        const ch = source[end];
        if (ch === '"' || ch === "'") {
          end = scanQuoted(source, end, ch, true);
          continue;
        }
        if (ch === ">") {
          end += 1;
          break;
        }
        end += 1;
      }
      const tagChunk = source.slice(i, end);
      tokenizeTagBody(tagChunk, tokens);
      i = end;

      // Delegate embedded <script> and <style> blocks
      const lowerTag = tagChunk.toLowerCase();
      if (/^<script(?:\s|>)/.test(lowerTag) && !lowerTag.endsWith("/>")) {
        const closeIdx = source.toLowerCase().indexOf("</script>", i);
        const bodyEnd = closeIdx === -1 ? len : closeIdx;
        if (bodyEnd > i) {
          for (const tok of tokenizeCLike(source.slice(i, bodyEnd), TS_SPEC)) {
            pushToken(tokens, tok.kind, tok.text);
          }
          i = bodyEnd;
        }
      } else if (/^<style(?:\s|>)/.test(lowerTag) && !lowerTag.endsWith("/>")) {
        const closeIdx = source.toLowerCase().indexOf("</style>", i);
        const bodyEnd = closeIdx === -1 ? len : closeIdx;
        if (bodyEnd > i) {
          for (const tok of tokenizeCss(source.slice(i, bodyEnd))) {
            pushToken(tokens, tok.kind, tok.text);
          }
          i = bodyEnd;
        }
      }
      continue;
    }

    // HTML entity
    if (source[i] === "&") {
      const ent = source.slice(i).match(/^&(?:#x[0-9a-fA-F]+|#\d+|[A-Za-z][A-Za-z0-9]+);/);
      if (ent) {
        pushToken(tokens, "literal", ent[0]);
        i += ent[0].length;
        continue;
      }
    }

    pushToken(tokens, null, source[i]);
    i += 1;
  }

  return tokens;
}

function tokenizeMarkdown(source: string): HighlightToken[] {
  const tokens: HighlightToken[] = [];
  let inFence = false;

  for (const { content, eol } of splitLinesPreservingNewlines(source)) {
    if (/^\s*(?:```|~~~)/.test(content)) {
      inFence = !inFence;
      pushToken(tokens, "comment", content);
      pushToken(tokens, null, eol);
      continue;
    }
    if (inFence) {
      pushToken(tokens, "string", content);
      pushToken(tokens, null, eol);
      continue;
    }
    if (/^\s*#{1,6}\s+/.test(content)) {
      pushToken(tokens, "tag", content);
      pushToken(tokens, null, eol);
      continue;
    }

    let line = content;
    const bq = line.match(/^(\s*>\s?)/);
    if (bq) {
      pushToken(tokens, "operator", bq[1]);
      line = line.slice(bq[1].length);
    } else {
      const list = line.match(/^(\s*(?:[-*+]|\d+\.)\s+)/);
      if (list) {
        pushToken(tokens, "keyword", list[1]);
        line = line.slice(list[1].length);
      }
    }

    let i = 0;
    while (i < line.length) {
      if (line[i] === "`") {
        const close = line.indexOf("`", i + 1);
        if (close !== -1) {
          pushToken(tokens, "string", line.slice(i, close + 1));
          i = close + 1;
          continue;
        }
      }
      if (line[i] === "*" && line[i + 1] === "*") {
        const close = line.indexOf("**", i + 2);
        if (close !== -1) {
          pushToken(tokens, "keyword", line.slice(i, close + 2));
          i = close + 2;
          continue;
        }
      }
      if (line[i] === "[") {
        const link = line.slice(i).match(/^(\[[^\]\n]+\])(\([^)\n]+\))/);
        if (link) {
          pushToken(tokens, "function", link[1]);
          pushToken(tokens, "string", link[2]);
          i += link[0].length;
          continue;
        }
      }
      pushToken(tokens, null, line[i]);
      i += 1;
    }
    pushToken(tokens, null, eol);
  }

  return tokens;
}

function tokenizeDiff(source: string): HighlightToken[] {
  const tokens: HighlightToken[] = [];
  for (const { content, eol } of splitLinesPreservingNewlines(source)) {
    if (
      content.startsWith("diff ") ||
      content.startsWith("index ") ||
      content.startsWith("--- ") ||
      content.startsWith("+++ ") ||
      content.startsWith("new file ") ||
      content.startsWith("deleted file ") ||
      content.startsWith("old mode ") ||
      content.startsWith("new mode ") ||
      content.startsWith("rename from ") ||
      content.startsWith("rename to ") ||
      content.startsWith("Binary files ")
    ) {
      pushToken(tokens, "diff-meta", content);
    } else if (content.startsWith("@@")) {
      pushToken(tokens, "diff-hunk", content);
    } else if (content.startsWith("+")) {
      pushToken(tokens, "diff-add", content);
    } else if (content.startsWith("-")) {
      pushToken(tokens, "diff-del", content);
    } else {
      pushToken(tokens, null, content);
    }
    pushToken(tokens, null, eol);
  }
  return tokens;
}

export function tokenizeCode(source: string, rawLang: string): HighlightToken[] | null {
  if (!source || exceedsHighlightLimits(source)) return null;
  const lang = normalizeHighlightLanguage(rawLang);
  if (!lang) return null;

  switch (lang) {
    case "rust":
      return tokenizeCLike(source, RUST_SPEC);
    case "ts":
      return tokenizeCLike(source, TS_SPEC);
    case "svelte":
      return tokenizeMarkup(source, true);
    case "python":
      return tokenizeCLike(source, PYTHON_SPEC);
    case "go":
      return tokenizeCLike(source, GO_SPEC);
    case "shell":
      return tokenizeShell(source);
    case "json":
      return tokenizeJson(source);
    case "yaml":
      return tokenizeYaml(source);
    case "toml":
      return tokenizeToml(source);
    case "sql":
      return tokenizeSql(source);
    case "markup":
      return tokenizeMarkup(source, false);
    case "css":
      return tokenizeCss(source);
    case "c":
      return tokenizeCLike(source, C_SPEC);
    case "cpp":
      return tokenizeCLike(source, CPP_SPEC);
    case "java":
      return tokenizeCLike(source, JAVA_SPEC);
    case "swift":
      return tokenizeCLike(source, SWIFT_SPEC);
    case "markdown":
      return tokenizeMarkdown(source);
    case "diff":
      return tokenizeDiff(source);
  }
}

/**
 * Highlight a sanitized `<pre><code>` element in-place using pure DOM nodes.
 * Guarantees `codeEl.textContent` remains byte-for-byte identical to the input
 * and never modifies `codeEl`'s `class` attribute.
 */
export function highlightCodeElement(codeEl: Element, rawLang: string): boolean {
  const source = codeEl.textContent ?? "";
  const tokens = tokenizeCode(source, rawLang);
  if (!tokens || !tokens.some((tok) => tok.kind !== null)) {
    return false;
  }

  const fragment = document.createDocumentFragment();
  for (const tok of tokens) {
    if (tok.kind === null) {
      fragment.append(document.createTextNode(tok.text));
    } else {
      const span = document.createElement("span");
      span.className = `tok-${tok.kind}`;
      span.textContent = tok.text;
      fragment.append(span);
    }
  }

  codeEl.replaceChildren(fragment);
  codeEl.setAttribute("data-highlighted", "true");
  return true;
}

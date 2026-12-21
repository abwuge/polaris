import type { ProjectTodo } from "./protocol/generated";

export type TodoAttrFilter = "all" | "with_source" | "with_description";
export type TodoSortOrder = "default" | "title_asc" | "described_first";

export interface TodoFilterCounts {
  all: number;
  with_source: number;
  with_description: number;
}

export interface TodoFilterOptions {
  query: string;
  attrFilter: TodoAttrFilter;
  sort: TodoSortOrder;
}

export const COLLAPSE_LINE_THRESHOLD = 4;
export const COLLAPSE_CHAR_THRESHOLD = 260;
export const COLLAPSE_MAX_HEIGHT_PX = 96;
export const COLLAPSE_HEIGHT_TOLERANCE_PX = 16;

export function hasTodoDescription(todo: Pick<ProjectTodo, "description">): boolean {
  return todo.description.trim().length > 0;
}

export function matchesTodoQuery(
  todo: Pick<ProjectTodo, "title" | "description">,
  query: string,
): boolean {
  const normalized = query.trim().toLowerCase();
  if (!normalized) return true;
  return `${todo.title} ${todo.description}`.toLowerCase().includes(normalized);
}

export function countTodoAttributes(todos: readonly ProjectTodo[]): TodoFilterCounts {
  let withSource = 0;
  let withDescription = 0;
  for (const todo of todos) {
    if (todo.source !== null) withSource++;
    if (hasTodoDescription(todo)) withDescription++;
  }
  return {
    all: todos.length,
    with_source: withSource,
    with_description: withDescription,
  };
}

export function filterTodosByQuery(
  todos: readonly ProjectTodo[],
  query: string,
): ProjectTodo[] {
  const normalized = query.trim().toLowerCase();
  if (!normalized) return [...todos];
  return todos.filter((todo) =>
    `${todo.title} ${todo.description}`.toLowerCase().includes(normalized),
  );
}

export function filterAndSortTodos(
  todos: readonly ProjectTodo[],
  options: TodoFilterOptions,
): ProjectTodo[] {
  const matched = filterTodosByQuery(todos, options.query).filter((todo) => {
    if (options.attrFilter === "with_source") return todo.source !== null;
    if (options.attrFilter === "with_description") return hasTodoDescription(todo);
    return true;
  });

  if (options.sort === "title_asc") {
    return matched.sort((a, b) =>
      a.title.localeCompare(b.title, undefined, { sensitivity: "base", numeric: true }),
    );
  }

  if (options.sort === "described_first") {
    return matched.sort((a, b) => {
      const aHas = hasTodoDescription(a) ? 0 : 1;
      const bHas = hasTodoDescription(b) ? 0 : 1;
      return aHas - bHas;
    });
  }

  return matched;
}

export function shouldCollapseTodoDescription(description: string): boolean {
  const trimmed = description.trim();
  if (!trimmed) return false;
  if (trimmed.length > COLLAPSE_CHAR_THRESHOLD) return true;
  const lines = trimmed.split(/\r?\n/);
  if (lines.length > COLLAPSE_LINE_THRESHOLD) return true;
  return /```/.test(trimmed);
}

export function formatTodoMarkdown(
  todo: Pick<ProjectTodo, "title" | "description">,
): string {
  const title = todo.title.trim();
  const description = todo.description.trim();
  if (!description) return title;
  return `${title}\n\n${description}`;
}

export function formatTodoChecklistMarkdown(
  todos: readonly Pick<ProjectTodo, "title" | "description" | "closed">[],
): string {
  return todos
    .map((todo) => {
      const checkbox = todo.closed ? "- [x]" : "- [ ]";
      const header = `${checkbox} ${todo.title.trim()}`;
      const description = todo.description.trim();
      if (!description) return header;
      const indented = description
        .split(/\r?\n/)
        .map((line) => (line.length > 0 ? `  ${line}` : ""))
        .join("\n");
      return `${header}\n${indented}`;
    })
    .join("\n");
}

import type { GitCommitSummary } from "./protocol/generated";

export const gitCommitContext = Symbol("polaris-git-commit-context");

const maxCommitSubjectChars = 76;

export type GitCommitResolverContext = {
  defaultWorkspace: () => string;
  connected: () => boolean;
  getCommit: (workspace: string, hash: string) => GitCommitSummary | null | undefined;
  requestCommits: (workspace: string, hashes: string[]) => void;
  notifyCopied?: (shortHash: string) => void;
};

/**
 * Matches standalone 7–40 hex Git commit hash candidates containing at least one digit
 * (avoiding all-letter English words such as "defaced" or "effaced").
 */
export function isCandidateGitHash(value: string): boolean {
  return (
    value.length >= 7 &&
    value.length <= 40 &&
    /^[0-9a-f]+$/i.test(value) &&
    /\d/.test(value)
  );
}

export function normalizeCommitSubject(subject: string | null | undefined): string {
  const compact = (subject ?? "").replace(/\s+/g, " ").trim();
  if (!compact) return "";
  const chars = Array.from(compact);
  return chars.length > maxCommitSubjectChars
    ? chars.slice(0, maxCommitSubjectChars - 1).join("").trimEnd() + "…"
    : compact;
}

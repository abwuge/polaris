import {
  FILE_LIMITS,
  TUNING_GROUPS,
  type AppSettings,
  type FileSettings,
} from "./protocol/generated";

export const fileFields = [
  { key: "max_file_mib", label: "maxFileSize" },
  { key: "max_files", label: "maxFiles" },
  { key: "max_total_mib", label: "maxTotalSize" },
] as const;

export function fileRange(files: FileSettings, key: keyof FileSettings) {
  return {
    min: key === "max_total_mib" ? Math.max(1, files.max_file_mib || 1) : 1,
    max: FILE_LIMITS[key],
  };
}

export function inRange(value: number, { min, max }: { min: number; max: number }) {
  return Number.isSafeInteger(value) && value >= min && value <= max;
}

// The same draft is shared across settings tabs, including collapsed groups.
export function invalidSection({ tuning, files }: AppSettings) {
  if (fileFields.some(({ key }) => !inRange(files[key], fileRange(files, key)))) return "execution";
  if (TUNING_GROUPS.some(({ fields }) => fields.some((field) => !inRange(tuning[field.key], field)))) {
    return "runtime";
  }
  return null;
}

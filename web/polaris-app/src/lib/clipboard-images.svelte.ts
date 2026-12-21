import type {
  ImageAttachment,
  ImageMime,
  UserFileAttachment,
} from "./protocol/generated";
import { t } from "./i18n";

const mimeTypes: Record<ImageMime, string> = {
  png: "image/png",
  jpeg: "image/jpeg",
  webp: "image/webp",
};
const extensionMimes: Record<string, ImageMime> = {
  png: "png",
  jpg: "jpeg",
  jpeg: "jpeg",
  webp: "webp",
};
const maxEncodedBytes = 64 * 1024 * 1024;
const maxDimension = 16384;
const inlineCache = new WeakMap<ImageAttachment, string | undefined>();

export function inlineImage(image: ImageAttachment): string | undefined {
  if (inlineCache.has(image)) return inlineCache.get(image);
  const mime = mimeTypes[image.mime];
  const valid =
    mime &&
    image.data.length > 0 &&
    image.data.length <= maxEncodedBytes &&
    /^[A-Za-z0-9+/]+={0,2}$/.test(image.data)
      ? `data:${mime};base64,${image.data}`
      : undefined;
  inlineCache.set(image, valid);
  return valid;
}

export function decodedBase64Bytes(base64: string): number {
  if (!base64.length) return 0;
  let padding = 0;
  if (base64.endsWith("==")) padding = 2;
  else if (base64.endsWith("=")) padding = 1;
  return Math.max(0, Math.floor((base64.length * 3) / 4) - padding);
}

export function hasDraggedFiles(event: DragEvent): boolean {
  const types = event.dataTransfer?.types;
  if (!types) return false;
  return Array.from(types).includes("Files");
}

function detectImageMime(file: File): ImageMime | undefined {
  const byType = (Object.keys(mimeTypes) as ImageMime[]).find(
    (key) => mimeTypes[key] === file.type.toLowerCase(),
  );
  if (byType) return byType;
  if (file.type && file.type !== "application/octet-stream") return undefined;
  const dot = file.name.lastIndexOf(".");
  if (dot < 0) return undefined;
  return extensionMimes[file.name.slice(dot + 1).toLowerCase()];
}

function sanitizeFileName(raw: string): string {
  const base = raw.split(/[\\/]/).pop()?.trim() ?? "";
  const cleaned = Array.from(base, (ch) => (ch.charCodeAt(0) < 32 ? "_" : ch)).join("");
  if (!cleaned || cleaned === "." || cleaned === "..") return "attachment";
  return cleaned.slice(0, 255);
}

function readBase64(blob: Blob): Promise<string> {
  if (blob.size === 0) return Promise.resolve("");
  return new Promise((resolve, reject) => {
    const reader = new FileReader();
    reader.onload = () => resolve(String(reader.result).split(",", 2)[1] ?? "");
    reader.onerror = () => reject(reader.error);
    reader.onabort = () => reject(new Error("File read cancelled"));
    reader.readAsDataURL(blob);
  });
}

function estimateBase64Bytes(byteLength: number): number {
  return Math.ceil(byteLength / 3) * 4;
}

function canvasToBlob(
  canvas: HTMLCanvasElement,
  mime: string,
  quality?: number,
): Promise<Blob | null> {
  return new Promise((resolve) => canvas.toBlob(resolve, mime, quality));
}

async function decodeImageSource(
  file: File,
): Promise<{
  width: number;
  height: number;
  draw: (ctx: CanvasRenderingContext2D, w: number, h: number) => void;
  close: () => void;
} | null> {
  if (typeof createImageBitmap === "function") {
    try {
      const bitmap = await createImageBitmap(file);
      return {
        width: bitmap.width,
        height: bitmap.height,
        draw: (ctx, w, h) => ctx.drawImage(bitmap, 0, 0, w, h),
        close: () => bitmap.close(),
      };
    } catch {
      // Fall through to HTMLImageElement fallback.
    }
  }
  if (typeof Image === "undefined" || typeof URL === "undefined") return null;
  const objectUrl = URL.createObjectURL(file);
  try {
    const img = await new Promise<HTMLImageElement>((resolve, reject) => {
      const el = new Image();
      el.onload = () => resolve(el);
      el.onerror = () => reject(new Error("Image decode failed"));
      el.src = objectUrl;
    });
    return {
      width: img.naturalWidth,
      height: img.naturalHeight,
      draw: (ctx, w, h) => ctx.drawImage(img, 0, 0, w, h),
      close: () => URL.revokeObjectURL(objectUrl),
    };
  } catch {
    URL.revokeObjectURL(objectUrl);
    return null;
  }
}

async function compressImageToBudget(
  file: File,
  budgetEncodedBytes: number,
  originalMime: ImageMime,
): Promise<ImageAttachment | null> {
  if (typeof document === "undefined") return null;
  const decoded = await decodeImageSource(file);
  if (!decoded || decoded.width <= 0 || decoded.height <= 0) {
    decoded?.close();
    return null;
  }
  try {
    const baseScale = Math.min(1, maxDimension / Math.max(decoded.width, decoded.height));
    const scales = [baseScale, baseScale * 0.75, baseScale * 0.5, baseScale * 0.35];
    const candidates: Array<{ mime: ImageMime; mimeType: string; qualities: number[] }> = [
      { mime: "webp", mimeType: "image/webp", qualities: [0.92, 0.84, 0.74] },
      { mime: "jpeg", mimeType: "image/jpeg", qualities: [0.92, 0.84, 0.74] },
    ];
    let best: { mime: ImageMime; blob: Blob; encodedLen: number } | null = null;
    for (const scale of scales) {
      const width = Math.max(1, Math.round(decoded.width * scale));
      const height = Math.max(1, Math.round(decoded.height * scale));
      const canvas = document.createElement("canvas");
      canvas.width = width;
      canvas.height = height;
      const ctx = canvas.getContext("2d");
      if (!ctx) continue;
      decoded.draw(ctx, width, height);
      for (const candidate of candidates) {
        for (const quality of candidate.qualities) {
          const blob = await canvasToBlob(canvas, candidate.mimeType, quality);
          if (!blob || blob.type !== candidate.mimeType) continue;
          const encodedLen = estimateBase64Bytes(blob.size);
          if (encodedLen <= budgetEncodedBytes) {
            return { mime: candidate.mime, data: await readBase64(blob) };
          }
          if (!best || encodedLen < best.encodedLen) {
            best = { mime: candidate.mime, blob, encodedLen };
          }
        }
      }
    }
    if (best && best.encodedLen < estimateBase64Bytes(file.size)) {
      return { mime: best.mime, data: await readBase64(best.blob) };
    }
    return { mime: originalMime, data: await readBase64(file) };
  } finally {
    decoded.close();
  }
}

function extractTransferFiles(list: DataTransfer | null): File[] {
  if (!list) return [];
  const files = Array.from(list.files);
  if (files.length) return files;
  const fallback: File[] = [];
  for (const item of list.items) {
    if (item.kind !== "file") continue;
    const file = item.getAsFile();
    if (file) fallback.push(file);
  }
  return fallback;
}

export class ClipboardImages {
  images = $state<ImageAttachment[]>([]);
  files = $state<UserFileAttachment[]>([]);
  reading = $state(false);
  error = $state("");

  get hasAny(): boolean {
    return this.images.length > 0 || this.files.length > 0;
  }

  async addFiles(input: Iterable<File> | FileList, disabled: boolean): Promise<void> {
    const incoming = Array.from(input);
    if (!incoming.length || disabled || this.reading) return;
    this.error = "";

    const existingBytes =
      this.images.reduce((total, image) => total + image.data.length, 0) +
      this.files.reduce((total, file) => total + file.data.length, 0);
    const remainingBytes = maxEncodedBytes - existingBytes;
    if (remainingBytes <= 0) {
      this.error = t("images.error.tooLarge");
      return;
    }

    const classified = incoming.map((file) => ({
      file,
      imageMime: detectImageMime(file),
    }));
    const nonImageEstimatedBytes = classified
      .filter((entry) => !entry.imageMime)
      .reduce((total, entry) => total + estimateBase64Bytes(entry.file.size), 0);
    if (nonImageEstimatedBytes > remainingBytes) {
      this.error = t("images.error.tooLarge");
      return;
    }
    const imageEntries = classified.filter((entry) => Boolean(entry.imageMime));
    const MAX_RAW_IMAGE_BYTES = 64 * 1024 * 1024;
    if (imageEntries.some((entry) => entry.file.size > MAX_RAW_IMAGE_BYTES)) {
      this.error = t("images.error.tooLarge");
      return;
    }
    const imageBudgetTotal = remainingBytes - nonImageEstimatedBytes;
    const estimatedImageBytes = imageEntries.reduce(
      (total, entry) => total + estimateBase64Bytes(entry.file.size),
      0,
    );
    const needsCompression = estimatedImageBytes > imageBudgetTotal;
    const perImageBudget = imageEntries.length
      ? Math.min(
          imageBudgetTotal,
          Math.max(64 * 1024, Math.floor(imageBudgetTotal / imageEntries.length)),
        )
      : 0;

    this.reading = true;
    try {
      const addedImages: ImageAttachment[] = [];
      const addedFiles: UserFileAttachment[] = [];

      const IMAGE_DECODE_CONCURRENCY = 2;
      type ProcessedEntry =
        | { kind: "image"; value: ImageAttachment }
        | { kind: "file"; value: UserFileAttachment };
      const results: ProcessedEntry[] = new Array(classified.length);
      let cursor = 0;

      const worker = async () => {
        while (true) {
          const idx = cursor++;
          if (idx >= classified.length) return;
          const entry = classified[idx];
          if (entry.imageMime) {
            if (needsCompression && estimateBase64Bytes(entry.file.size) > perImageBudget) {
              const compressed = await compressImageToBudget(
                entry.file,
                perImageBudget,
                entry.imageMime,
              );
              if (compressed) {
                results[idx] = { kind: "image", value: compressed };
                continue;
              }
            }
            const data = await readBase64(entry.file);
            const attachment: ImageAttachment = { mime: entry.imageMime, data };
            if (inlineImage(attachment)) {
              results[idx] = { kind: "image", value: attachment };
            } else {
              results[idx] = {
                kind: "file",
                value: { name: sanitizeFileName(entry.file.name), data },
              };
            }
            continue;
          }
          results[idx] = {
            kind: "file",
            value: {
              name: sanitizeFileName(entry.file.name),
              data: await readBase64(entry.file),
            },
          };
        }
      };

      const workerCount = Math.min(IMAGE_DECODE_CONCURRENCY, classified.length);
      await Promise.all(Array.from({ length: workerCount }, () => worker()));

      for (const item of results) {
        if (item.kind === "image") addedImages.push(item.value);
        else addedFiles.push(item.value);
      }

      const addedBytes =
        addedImages.reduce((total, image) => total + image.data.length, 0) +
        addedFiles.reduce((total, file) => total + file.data.length, 0);
      if (existingBytes + addedBytes > maxEncodedBytes) {
        this.error = t("images.error.tooLarge");
        return;
      }
      if (!addedImages.every(inlineImage)) throw new Error("Invalid image data");
      if (addedImages.length) this.images = [...this.images, ...addedImages];
      if (addedFiles.length) this.files = [...this.files, ...addedFiles];
    } catch {
      this.error = t("images.error.readFailed");
    } finally {
      this.reading = false;
    }
  }

  async paste(event: ClipboardEvent, disabled: boolean): Promise<void> {
    const clipboard = event.clipboardData;
    if (!clipboard) return;
    const files = extractTransferFiles(clipboard);
    if (!files.length) return;
    if (!clipboard.types.includes("text/plain")) event.preventDefault();
    await this.addFiles(files, disabled);
  }

  async drop(event: DragEvent, disabled: boolean): Promise<void> {
    const files = extractTransferFiles(event.dataTransfer);
    if (!files.length) return;
    await this.addFiles(files, disabled);
  }

  remove(index: number): void {
    this.images = this.images.filter((_, i) => i !== index);
    this.error = "";
  }

  removeFile(index: number): void {
    this.files = this.files.filter((_, i) => i !== index);
    this.error = "";
  }

  replace(images: ImageAttachment[], files: UserFileAttachment[] = []): void {
    this.images = [...images];
    this.files = [...files];
    this.error = "";
  }

  clear(): void {
    this.images = [];
    this.files = [];
    this.error = "";
  }
}

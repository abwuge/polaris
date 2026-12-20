import type { ImageAttachment, ImageMime } from "./protocol/generated";
import { t } from "./i18n";

const mimeTypes: Record<ImageMime, string> = {
  png: "image/png", jpeg: "image/jpeg", webp: "image/webp",
};
const maxImages = 12;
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

function readBase64(blob: Blob): Promise<string> {
  return new Promise((resolve, reject) => {
    const reader = new FileReader();
    reader.onload = () => resolve(String(reader.result).split(",", 2)[1] ?? "");
    reader.onerror = () => reject(reader.error);
    reader.onabort = () => reject(new Error("Image read cancelled"));
    reader.readAsDataURL(blob);
  });
}

function estimateBase64Bytes(byteLength: number): number {
  return Math.ceil(byteLength / 3) * 4;
}

function canvasToBlob(canvas: HTMLCanvasElement, mime: string, quality?: number): Promise<Blob | null> {
  return new Promise(resolve => canvas.toBlob(resolve, mime, quality));
}

async function decodeImageSource(file: File): Promise<{ width: number; height: number; draw: (ctx: CanvasRenderingContext2D, w: number, h: number) => void; close: () => void } | null> {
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
    let best: ImageAttachment | null = null;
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
          if (!best || encodedLen < best.data.length) {
            best = { mime: candidate.mime, data: await readBase64(blob) };
          }
        }
      }
    }
    if (best && best.data.length < estimateBase64Bytes(file.size)) return best;
    return { mime: originalMime, data: await readBase64(file) };
  } finally {
    decoded.close();
  }
}

export class ClipboardImages {
  images = $state<ImageAttachment[]>([]);
  reading = $state(false);
  error = $state("");

  async paste(event: ClipboardEvent, disabled: boolean): Promise<void> {
    const clipboard = event.clipboardData;
    if (!clipboard) return;
    const files = Array.from(clipboard.files).filter(file => file.type.startsWith("image/"));
    if (!files.length) {
      for (const item of clipboard.items) {
        if (item.kind !== "file" || !item.type.startsWith("image/")) continue;
        const file = item.getAsFile();
        if (file) files.push(file);
      }
    }
    if (!files.length) return;
    if (!clipboard.types.includes("text/plain")) event.preventDefault();
    if (disabled || this.reading) return;
    this.error = "";
    const types = files.map(file => (Object.keys(mimeTypes) as ImageMime[]).find(key => mimeTypes[key] === file.type));
    if (types.some(type => !type)) {
      this.error = t("images.error.unsupportedType");
      return;
    }
    if (this.images.length + files.length > maxImages) {
      this.error = t("images.error.tooMany");
      return;
    }
    const existingBytes = this.images.reduce((total, image) => total + image.data.length, 0);
    const remainingBytes = maxEncodedBytes - existingBytes;
    if (remainingBytes <= 0) {
      this.error = t("images.error.tooLarge");
      return;
    }
    const estimatedNewBytes = files.reduce((total, file) => total + estimateBase64Bytes(file.size), 0);
    const needsCompression = estimatedNewBytes > remainingBytes;
    const perFileBudget = Math.max(256 * 1024, Math.floor(remainingBytes / files.length));

    this.reading = true;
    try {
      const additions = await Promise.all(
        files.map(async (file, index): Promise<ImageAttachment> => {
          const mime = types[index]!;
          if (needsCompression && estimateBase64Bytes(file.size) > perFileBudget) {
            const compressed = await compressImageToBudget(file, perFileBudget, mime);
            if (compressed) return compressed;
          }
          return { mime, data: await readBase64(file) };
        }),
      );
      const addedBytes = additions.reduce((total, image) => total + image.data.length, 0);
      if (existingBytes + addedBytes > maxEncodedBytes) {
        this.error = t("images.error.tooLarge");
        return;
      }
      if (!additions.every(inlineImage)) throw new Error("Invalid image data");
      this.images = [...this.images, ...additions];
    } catch {
      this.error = t("images.error.readFailed");
    } finally {
      this.reading = false;
    }
  }

  remove(index: number): void {
    this.images = this.images.filter((_, i) => i !== index);
    this.error = "";
  }

  replace(images: ImageAttachment[]): void {
    this.images = [...images];
    this.error = "";
  }

  clear(): void {
    this.images = [];
    this.error = "";
  }
}

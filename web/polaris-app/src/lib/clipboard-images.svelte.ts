import type { ImageAttachment, ImageMime } from "./protocol/generated";

const mimeTypes: Record<ImageMime, string> = {
  png: "image/png", jpeg: "image/jpeg", webp: "image/webp",
};
const maxImages = 4;
const maxEncodedBytes = 2 * 1024 * 1024;

export function inlineImage(image: ImageAttachment): string | undefined {
  const mime = mimeTypes[image.mime];
  return mime && image.data.length <= maxEncodedBytes && /^[A-Za-z0-9+/]+={0,2}$/.test(image.data)
    ? `data:${mime};base64,${image.data}` : undefined;
}

function readBase64(file: File): Promise<string> {
  return new Promise((resolve, reject) => {
    const reader = new FileReader();
    reader.onload = () => resolve(String(reader.result).split(",", 2)[1] ?? "");
    reader.onerror = () => reject(reader.error);
    reader.onabort = () => reject(new Error("Image read cancelled"));
    reader.readAsDataURL(file);
  });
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
      this.error = "请粘贴 PNG、JPEG 或 WebP 图片";
      return;
    }
    if (this.images.length + files.length > maxImages) {
      this.error = "每条消息最多可附加 4 张图片";
      return;
    }
    const encodedBytes = this.images.reduce((total, image) => total + image.data.length, 0)
      + files.reduce((total, file) => total + Math.ceil(file.size / 3) * 4, 0);
    if (encodedBytes > maxEncodedBytes) {
      this.error = "图片编码后合计不能超过 2 MiB；请缩小图片或移除部分图片";
      return;
    }
    this.reading = true;
    try {
      const additions = await Promise.all(files.map(async (file, index) => ({ mime: types[index]!, data: await readBase64(file) })));
      if (!additions.every(inlineImage)) throw new Error("Invalid image data");
      this.images = [...this.images, ...additions];
    } catch {
      this.error = "无法读取图片，请重新粘贴";
    } finally {
      this.reading = false;
    }
  }

  remove(index: number): void {
    this.images = this.images.filter((_, i) => i !== index);
    this.error = "";
  }

  clear(): void {
    this.images = [];
    this.error = "";
  }
}

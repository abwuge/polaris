<script lang="ts">
  import { X } from "@lucide/svelte";
  import { inlineImage } from "../lib/clipboard-images.svelte";
  import { t } from "../lib/i18n";
  import type { ImageAttachment } from "../lib/protocol/generated";

  let { images, remove, disabled = false }: {
    images: ImageAttachment[];
    remove?: (index: number) => void;
    disabled?: boolean;
  } = $props();
</script>

{#if images.length}
  <div class="images" aria-label={remove ? t("images.pendingLabel") : t("images.attachedLabel")}>
    {#each images as image, index}
      {@const src = inlineImage(image)}
      {#if src}
        <div class="preview">
          <img {src} alt={t("images.alt", { index: index + 1 })} />
          {#if remove}
            <button type="button" class="sm ghost" aria-label={t("images.remove", { index: index + 1 })} {disabled} onclick={() => remove?.(index)}>
              <X size={14} />
            </button>
          {/if}
        </div>
      {/if}
    {/each}
  </div>
{/if}

<style>
  .images { display: flex; flex-wrap: wrap; gap: 8px; margin: 6px 0; }
  .preview { position: relative; max-width: 100%; }
  img { display: block; width: auto; height: auto; max-width: min(100%, 224px); max-height: 156px; border-radius: 6px; }
  .preview:has(button) img { max-width: 112px; max-height: 88px; }
  button { position: absolute; top: 2px; right: 2px; background: var(--surface); }
</style>

<script lang="ts">
  import InfoHint from "./InfoHint.svelte";
  import { t } from "../lib/i18n";

  let {
    label,
    value = $bindable(),
    min = 1,
    placeholder,
    unit = "",
    hint = "",
  }: {
    label: string;
    value: number | null;
    min?: number;
    placeholder?: string;
    unit?: string;
    hint?: string;
  } = $props();

  const resolvedPlaceholder = $derived(placeholder ?? t("common.unlimited"));
</script>

<div class="field">
  <span class="field-label">
    <span>{label}</span>
    {#if hint}
      <InfoHint text={hint} label={t("common.helpFor", { label })} />
    {/if}
  </span>
  {#if unit}
    <div class="unit-input">
      <input
        type="number"
        aria-label={label}
        {min}
        placeholder={resolvedPlaceholder}
        value={value ?? ""}
        oninput={(event) => {
          value =
            event.currentTarget.value === ""
              ? null
              : event.currentTarget.valueAsNumber;
        }}
      />
      <span class="unit-suffix" aria-hidden="true">{unit}</span>
    </div>
  {:else}
    <input
      type="number"
      aria-label={label}
      {min}
      placeholder={resolvedPlaceholder}
      value={value ?? ""}
      oninput={(event) => {
        value =
          event.currentTarget.value === ""
            ? null
            : event.currentTarget.valueAsNumber;
      }}
    />
  {/if}
</div>

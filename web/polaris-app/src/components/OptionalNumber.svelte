<script lang="ts">
  let {
    label,
    value = $bindable(),
    min = 1,
    placeholder = "不设限",
  }: {
    label: string;
    value: number | null;
    min?: number;
    placeholder?: string;
  } = $props();
</script>

<div class="field">
  <span class="field-label">{label}</span>
  <input
    type="number"
    aria-label={label}
    {min}
    {placeholder}
    value={value ?? ""}
    oninput={(event) => {
      value =
        event.currentTarget.value === ""
          ? null
          : event.currentTarget.valueAsNumber;
    }}
  />
</div>

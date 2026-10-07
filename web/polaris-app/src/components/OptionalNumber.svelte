<script lang="ts">
  let { label, value = $bindable(), min = 1, placeholder = "不设限" }: {
    label: string; value: number | null; min?: number; placeholder?: string;
  } = $props();
</script>

<label>{label}<input type="number" {min} {placeholder} value={value ?? ""}
  oninput={(event) => { value = event.currentTarget.value === "" ? null : event.currentTarget.valueAsNumber; }} /></label>

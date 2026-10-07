# Polaris icon

`polaris-icon.png` is the original transparent image generated with the built-in
imagegen tool. `polaris.icns` contains the macOS icon sizes. The web app uses a
128px copy at `web/polaris-app/public/polaris-icon.png`.

To rebuild the packaged assets on macOS, run `bash scripts/build-icons.sh`.

## Generation prompt

```text
Use case: logo-brand
Asset type: finished macOS application icon for Polaris, a personal AI workspace for tasks and memory.
Primary request: design a distinctive, beautifully finished North Star application icon, matching Polaris's calm sage and forest-green interface.
Subject: a single bold four-point guiding star. The north and south points are longer than the east and west points. Four subtly faceted planes meet at its luminous center, suggesting direction and clarity. One continuous strong silhouette, readable at 16 and 32 pixels.
Style/medium: refined dimensional app icon, precise geometric edges, restrained soft bevels and satin finish. Modern, quiet, confident.
Color palette: deep forest green rounded-square tile with a subtle lighter sage glow near the center; warm ivory and pale mint star, slight tonal facets.
Composition/framing: one icon only, perfectly centered, straight-on orthographic view. A macOS rounded-square tile occupies about 86% of the square canvas with generous transparent margin outside; the star occupies about 62% of the tile. Balanced spacing and large simple forms.
Lighting: subtle upper-left studio light, gentle inner depth; very restrained shadow.
Constraints: export a real transparent alpha background outside the rounded-square tile. Square high-resolution output suitable for a 1024px master. No words, letters, numbers, watermark, compass ring, secondary stars, tiny decorations, scenery, frame, device mockup, or busy texture. Preserve clean small-size legibility.
```

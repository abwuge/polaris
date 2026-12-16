declare module "virtual:artifact-preview-source" {
  const source: string;
  export const previewArtifactData: Record<string, string>;
  export const previewArtifactRefs: import("../lib/protocol/generated").ArtifactRef[];
  export default source;
}

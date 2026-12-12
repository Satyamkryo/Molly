/** Shapes shared by the podium panel and the workspace asset list.
 * These mirror the Rust core's asset DTOs camelCase-serialised. */

export interface AssetTraitsView {
  triangleCount: number;
  vertexCount: number;
  hasTexture: boolean;
  hasUv: boolean;
  hasRigOrSkin: boolean;
  hasNamedParts: boolean;
  namedParts: string[];
  boundsMin: [number, number, number];
  boundsMax: [number, number, number];
}

export interface AssetVersionView {
  id: string;
  assetId: string;
  workspaceId: string;
  versionNumber: number;
  parentVersionId: string | null;
  blobHash: string;
  kind: string;
  mime: string;
  toolId: string;
  jobId: string | null;
  paramsJson: string;
  traits: AssetTraitsView;
  byteLen: number;
  createdAtMs: number;
  path: string;
  /** True when a completed job delivered this version (the
   * default), or it was stored directly with no job. Candidate
   * versions from running/failed/cancelled runs are false. */
  delivered?: boolean;
}

export interface AssetBundleView {
  asset: { id: string; workspaceId: string; name: string; createdAtMs: number };
  versions: AssetVersionView[];
}

export interface ExportOutcomeView {
  fileName: string;
  path: string;
}

export interface ExportDirView {
  path: string;
  isCustom: boolean;
}

export function traitSummary(traits: AssetTraitsView): string {
  const present: string[] = [];
  if (traits.hasTexture) present.push("textured");
  if (traits.hasUv) present.push("UV-ready");
  if (traits.hasRigOrSkin) present.push("rigged");
  if (traits.hasNamedParts) present.push("named parts");
  return present.length > 0 ? present.join(" · ") : "plain mesh";
}

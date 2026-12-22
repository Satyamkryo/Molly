import { describe, expect, it } from "vitest";
import { buildGalleryItems, filterGalleryItems } from "./Gallery";
import type { AssetBundleView, AssetVersionView } from "../podium/types";

function version(partial: Partial<AssetVersionView>): AssetVersionView {
  return {
    id: "v1",
    assetId: "a1",
    workspaceId: "ws1",
    versionNumber: 1,
    parentVersionId: null,
    blobHash: "h",
    kind: "glb",
    mime: "model/gltf-binary",
    toolId: "generate",
    jobId: null,
    paramsJson: "{}",
    traits: {
      triangleCount: 12,
      vertexCount: 8,
      hasTexture: false,
      hasUv: false,
      hasRigOrSkin: false,
      hasNamedParts: false,
      namedParts: [],
      boundsMin: [0, 0, 0],
      boundsMax: [1, 1, 1],
    },
    byteLen: 100,
    createdAtMs: 1000,
    path: "E:\\seed\\a.glb",
    ...partial,
  };
}

describe("gallery items", () => {
  const assets: AssetBundleView[] = [
    {
      asset: { id: "a1", workspaceId: "ws1", name: "Chest", createdAtMs: 900 },
      versions: [
        version({ id: "glb2", versionNumber: 2, createdAtMs: 3000 }),
        version({
          id: "img-as-version",
          kind: "image",
          mime: "image/png",
          versionNumber: 1,
          createdAtMs: 2000,
        }),
      ],
    },
  ];
  const cards = [
    {
      id: "c1",
      workspaceId: "ws1",
      versionId: "img-as-version",
      state: "ready",
      createdAtMs: 2000,
    },
    { id: "c2", workspaceId: "ws1", versionId: null, state: "creating", createdAtMs: 4000 },
  ];
  const titles = new Map([["ws1", "Worn treasure chest"]]);

  it("lists ready pictures once and GLB versions as 3D, newest first", () => {
    const items = buildGalleryItems(assets, cards, titles);
    expect(items.map((i) => i.key)).toEqual(["3d:glb2", "image:c1"]);
    const image = items[1];
    expect(image?.kind).toBe("image");
    if (image?.kind === "image") expect(image.title).toBe("Worn treasure chest");
  });

  it("filters by tab", () => {
    const items = buildGalleryItems(assets, cards, titles);
    expect(filterGalleryItems(items, "images")).toHaveLength(1);
    expect(filterGalleryItems(items, "3d")).toHaveLength(1);
    expect(filterGalleryItems(items, "all")).toHaveLength(2);
  });
});

describe("gallery hides undelivered attempts", () => {
  it("lists only delivered GLB versions", () => {
    const bundle: AssetBundleView = {
      asset: { id: "a1", workspaceId: "ws1", name: "Chest", createdAtMs: 900 },
      versions: [
        version({ id: "delivered", versionNumber: 1, createdAtMs: 1000, delivered: true }),
        version({ id: "rejected", versionNumber: 2, createdAtMs: 2000, delivered: false }),
      ],
    };
    const items = buildGalleryItems([bundle], [], new Map());
    expect(items.map((i) => i.key)).toEqual(["3d:delivered"]);
  });
});

import { useEffect, useState, type ReactNode } from "react";
import type { AssetBundleView } from "../podium/types";
import { CubeIcon } from "./icons";

export interface GalleryImageItem {
  key: string;
  kind: "image";
  cardId: string;
  workspaceId: string;
  versionId: string;
  title: string;
  createdAtMs: number;
}

export interface GalleryAssetItem {
  key: string;
  kind: "3d";
  assetId: string;
  workspaceId: string;
  versionId: string;
  versionNumber: number;
  name: string;
  createdAtMs: number;
}

export type GalleryItem = GalleryImageItem | GalleryAssetItem;
export type GalleryTab = "all" | "images" | "3d";

/** Builds Gallery entries from the store-wide listing: one entry
 * per ready reference card (its current version) and one per GLB
 * version. Image-kind versions belong to their card and are not
 * listed twice as assets. */
export function buildGalleryItems(
  assets: AssetBundleView[],
  imageCards: {
    id: string;
    workspaceId: string;
    versionId: string | null;
    state: string;
    createdAtMs: number;
  }[],
  workspaceTitles: ReadonlyMap<string, string>,
): GalleryItem[] {
  const items: GalleryItem[] = [];
  for (const card of imageCards) {
    if (card.state !== "ready" || !card.versionId) continue;
    items.push({
      key: `image:${card.id}`,
      kind: "image",
      cardId: card.id,
      workspaceId: card.workspaceId,
      versionId: card.versionId,
      title: workspaceTitles.get(card.workspaceId) ?? "Reference picture",
      createdAtMs: card.createdAtMs,
    });
  }
  for (const bundle of assets) {
    for (const version of bundle.versions) {
      if (version.kind !== "glb") continue;
      // Only delivered models: rejected attempts and candidates of
      // runs that never delivered them stay hidden.
      if (version.delivered === false) continue;
      items.push({
        key: `3d:${version.id}`,
        kind: "3d",
        assetId: bundle.asset.id,
        workspaceId: version.workspaceId,
        versionId: version.id,
        versionNumber: version.versionNumber,
        name: bundle.asset.name,
        createdAtMs: version.createdAtMs,
      });
    }
  }
  items.sort((a, b) => b.createdAtMs - a.createdAtMs);
  return items;
}

export function filterGalleryItems(items: GalleryItem[], tab: GalleryTab): GalleryItem[] {
  if (tab === "all") return items;
  if (tab === "images") return items.filter((i) => i.kind === "image");
  return items.filter((i) => i.kind === "3d");
}

interface Props {
  items: GalleryItem[];
  loading: boolean;
  imageUrlFor: (versionId: string) => Promise<string>;
  onOpenImage: (item: GalleryImageItem) => void;
  onOpenAsset: (item: GalleryAssetItem) => void;
  composer: ReactNode;
}

/** Gallery: everything made, across workspaces, with All / Images /
 * 3D assets tabs. Images open the image modal; 3D assets open in
 * the podium of their own workspace. */
export default function Gallery({
  items,
  loading,
  imageUrlFor,
  onOpenImage,
  onOpenAsset,
  composer,
}: Props) {
  const [tab, setTab] = useState<GalleryTab>("all");
  const [urls, setUrls] = useState<Record<string, string>>({});
  const shown = filterGalleryItems(items, tab);

  useEffect(() => {
    let cancelled = false;
    for (const item of items) {
      if (item.kind !== "image") continue;
      const versionId = item.versionId;
      void imageUrlFor(versionId)
        .then((url) => {
          if (!cancelled) setUrls((prev) => (prev[versionId] ? prev : { ...prev, [versionId]: url }));
        })
        .catch(() => {});
    }
    return () => {
      cancelled = true;
    };
    // Fetch thumbs once per item set; imageUrlFor is stable in App.
    // The versionId is part of the identity: a revised image with
    // the same card key must still fetch its new version.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [items.map((i) => `${i.key}:${i.kind === "image" ? i.versionId ?? "" : ""}`).join(",")]);

  const tabs: { id: GalleryTab; label: string }[] = [
    { id: "all", label: "All" },
    { id: "images", label: "Images" },
    { id: "3d", label: "3D assets" },
  ];

  return (
    <div className="gallery-screen">
      <div className="gallery-scroll">
        <h1 className="screen-title">Gallery</h1>
        <div className="pill-tabs" role="tablist" aria-label="Gallery filter">
          {tabs.map((t) => (
            <button
              key={t.id}
              type="button"
              role="tab"
              aria-selected={tab === t.id}
              className={tab === t.id ? "pill-tab active" : "pill-tab"}
              onClick={() => setTab(t.id)}
            >
              {t.label}
            </button>
          ))}
        </div>
        {loading ? (
          <p className="screen-muted">Loading your gallery…</p>
        ) : shown.length === 0 ? (
          <div className="empty-state">
            <CubeIcon size={40} />
            <p className="empty-state-title">
              {items.length === 0 ? "Nothing made yet" : "Nothing in this view"}
            </p>
            <p className="empty-state-text">
              {items.length === 0
                ? "Pictures and models you make will appear here, across every chat."
                : "Try another tab, or describe something new below."}
            </p>
          </div>
        ) : (
          <div className="gallery-grid">
            {shown.map((item) =>
              item.kind === "image" ? (
                <button
                  key={item.key}
                  type="button"
                  className="gallery-tile gallery-tile-image"
                  aria-label={`${item.title} reference picture. Open larger.`}
                  onClick={() => onOpenImage(item)}
                >
                  {urls[item.versionId] ? (
                    <img src={urls[item.versionId]} alt="" />
                  ) : (
                    <span className="silhouette gallery-silhouette" aria-hidden="true" />
                  )}
                  <span className="gallery-tile-caption">{item.title}</span>
                </button>
              ) : (
                <button
                  key={item.key}
                  type="button"
                  className="gallery-tile gallery-tile-3d"
                  aria-label={`${item.name}, 3D asset version ${item.versionNumber}. Open in podium.`}
                  onClick={() => onOpenAsset(item)}
                >
                  <span className="gallery-badge">3D</span>
                  <CubeIcon size={56} />
                  <span className="gallery-tile-caption">
                    {item.name} · Version {item.versionNumber}
                  </span>
                </button>
              ),
            )}
          </div>
        )}
      </div>
      <div className="gallery-composer">{composer}</div>
    </div>
  );
}

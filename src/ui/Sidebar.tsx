import { memo, useEffect, useRef, useState } from "react";
import {
  CubeIcon,
  GalleryIcon,
  HomeIcon,
  PanelIcon,
  PencilIcon,
  SearchIcon,
  SettingsIcon,
  TrashIcon,
} from "./icons";

export interface ChatListWorkspace {
  id: string;
  title: string;
}

/** Chats shown for a search query (case-insensitive title match). */
export function filterChats<T extends ChatListWorkspace>(workspaces: T[], query: string): T[] {
  const q = query.trim().toLowerCase();
  if (!q) return workspaces;
  return workspaces.filter((w) => w.title.toLowerCase().includes(q));
}

/** Chat list order: newest activity first, so a new chat appears at
 * the top of the list instead of at the bottom. */
export function orderChatsNewestFirst<
  T extends { createdAtMs: number; updatedAtMs?: number },
>(workspaces: T[]): T[] {
  return [...workspaces].sort(
    (a, b) =>
      (b.updatedAtMs ?? b.createdAtMs) - (a.updatedAtMs ?? a.createdAtMs) ||
      b.createdAtMs - a.createdAtMs,
  );
}

/** The workspace a click may switch to: the requested one when it
 * still exists, otherwise no switch. */
export function resolveChatSelection(
  workspaces: ChatListWorkspace[],
  requestedId: string,
): string | null {
  return workspaces.some((w) => w.id === requestedId) ? requestedId : null;
}

export type SidebarScreen = "chat" | "gallery" | "settings";

interface Props {
  screen: SidebarScreen;
  workspaces: ChatListWorkspace[];
  currentId: string | null;
  collapsed: boolean;
  onToggleCollapsed: () => void;
  onHome: () => void;
  onGallery: () => void;
  onSettings: () => void;
  onNewChat: () => void;
  onSelect: (id: string) => void;
  onRename: (id: string, title: string) => void;
  /** Delete a chat and everything in it (after the inline confirm). */
  onDelete: (id: string) => void;
  /** Real status word for the open chat ("Running", "Ready"); other
   * chats carry no word rather than an invented one. */
  currentStatus?: string | null;
  currentStatusTone?: "running" | "success" | "muted";
}

/**
 * Left sidebar per the designs: a 52px icon rail (Home, Gallery,
 * Settings), the one allowed separator line between rail and chat list,
 * then the wordmark, search, New chat and the chat list from the
 * store. Collapsing leaves the rail only. Memoized: streaming chat
 * text elsewhere on the screen does not re-render the list.
 */
function Sidebar(props: Props) {
  const {
    screen,
    workspaces,
    currentId,
    collapsed,
    onToggleCollapsed,
    onHome,
    onGallery,
    onSettings,
    onNewChat,
    onSelect,
    onRename,
    onDelete,
    currentStatus = null,
    currentStatusTone = "muted",
  } = props;
  const [searchOpen, setSearchOpen] = useState(false);
  const [deletingId, setDeletingId] = useState<string | null>(null);
  /** Chat-list drawer, used at narrow widths where the panel
   * cannot sit beside the rail (see the 1024px rules in
   * styles.css): the rail's Chats button toggles it there. */
  const [chatsOpen, setChatsOpen] = useState(false);
  const [query, setQuery] = useState("");
  const [renamingId, setRenamingId] = useState<string | null>(null);
  const [renameDraft, setRenameDraft] = useState("");
  const searchRef = useRef<HTMLInputElement | null>(null);
  const renameRef = useRef<HTMLInputElement | null>(null);
  const chatsButtonRef = useRef<HTMLButtonElement | null>(null);

  useEffect(() => {
    if (searchOpen) searchRef.current?.focus();
  }, [searchOpen]);

  useEffect(() => {
    if (renamingId) {
      renameRef.current?.focus();
      renameRef.current?.select();
    }
  }, [renamingId]);

  const chatsButton = (
    <button
      ref={chatsButtonRef}
      type="button"
      className="rail-btn rail-chats-btn"
      aria-label="Chats"
      aria-expanded={chatsOpen}
      onClick={() => {
        if (collapsed) {
          // Expand first; the expanded sidebar renders the drawer.
          setChatsOpen(true);
          onToggleCollapsed();
        } else {
          setChatsOpen((v) => !v);
        }
      }}
    >
      <PanelIcon size={24} />
    </button>
  );

  // Rail navigation closes the narrow drawer so it never covers
  // the newly selected screen; New chat already does this below
  // and additionally moves focus to the composer via goHome.
  const navigateClosingDrawer = (navigate: () => void) => () => {
    if (chatsOpen) {
      chatsButtonRef.current?.focus();
      setChatsOpen(false);
    }
    navigate();
  };

  const railButton = (label: string, active: boolean, onClick: () => void, icon: React.ReactNode) => (
    <button
      type="button"
      className={active ? "rail-btn active" : "rail-btn"}
      aria-label={label}
      aria-current={active ? "page" : undefined}
      onClick={navigateClosingDrawer(onClick)}
    >
      {icon}
    </button>
  );

  if (collapsed) {
    return (
      <nav className="sidebar sidebar-collapsed" aria-label="Sidebar collapsed">
        <div className="rail">
          <button
            type="button"
            className="rail-btn"
            aria-label="Expand sidebar"
            onClick={onToggleCollapsed}
          >
            <PanelIcon size={18} />
          </button>
          {railButton("Home", screen === "chat", onHome, <HomeIcon size={24} />)}
          {railButton("Gallery", screen === "gallery", onGallery, <GalleryIcon size={24} />)}
          {chatsButton}
          <div className="rail-spacer" />
          {railButton("Settings", screen === "settings", onSettings, <SettingsIcon size={24} />)}
        </div>
      </nav>
    );
  }

  const shown = filterChats(workspaces, query);

  const commitRename = () => {
    if (!renamingId) return;
    const title = renameDraft.trim();
    if (title) onRename(renamingId, title);
    setRenamingId(null);
  };

  return (
    <div className={chatsOpen ? "sidebar chats-open" : "sidebar"}>
      <nav className="rail" aria-label="Sections">
        {railButton("Home", screen === "chat", onHome, <HomeIcon size={24} />)}
        {railButton("Gallery", screen === "gallery", onGallery, <GalleryIcon size={24} />)}
        {chatsButton}
        <div className="rail-spacer" />
        {railButton("Settings", screen === "settings", onSettings, <SettingsIcon size={24} />)}
      </nav>
      <div className="rail-separator" role="separator" aria-orientation="vertical" aria-hidden="true" />
      <div className="chat-list-panel">
        <div className="sidebar-head">
          <span className="wordmark">Molly</span>
          <div className="sidebar-head-actions">
            <button
              type="button"
              className="icon-btn sidebar-icon-btn"
              aria-label={searchOpen ? "Close search" : "Search chats"}
              aria-expanded={searchOpen}
              onClick={() => {
                setSearchOpen((v) => !v);
                if (searchOpen) setQuery("");
              }}
            >
              <SearchIcon size={16} />
            </button>
            <button
              type="button"
              className="icon-btn sidebar-icon-btn"
              aria-label="Collapse sidebar"
              onClick={onToggleCollapsed}
            >
              <PanelIcon size={18} />
            </button>
          </div>
        </div>
        {searchOpen ? (
          <input
            ref={searchRef}
            className="sidebar-search"
            value={query}
            onChange={(e) => setQuery(e.target.value)}
            onKeyDown={(e) => {
              if (e.key === "Escape") {
                setQuery("");
                setSearchOpen(false);
              }
            }}
            placeholder="Search chats"
            aria-label="Search chats"
          />
        ) : null}
        <button
          type="button"
          className="new-chat-btn"
          onClick={() => {
            setChatsOpen(false);
            onNewChat();
          }}
        >
          <PencilIcon size={16} />
          New chat
        </button>
        <div className="chat-list" aria-label="Chats">
          {workspaces.length === 0 ? null : (
            <>
              <div className="chat-list-caption">Chats</div>
              {shown.length === 0 ? (
                <p className="chat-list-empty">No chats match “{query}”.</p>
              ) : (
            shown.map((workspace) => {
              const active = workspace.id === currentId && screen === "chat";
              const renaming = renamingId === workspace.id;
              return (
                <div
                  key={workspace.id}
                  className={active ? "chat-row active" : "chat-row"}
                >
                  {deletingId === workspace.id ? (
                    <>
                      <span className="chat-delete-text">Delete this chat?</span>
                      <button
                        type="button"
                        className="btn btn-danger-ghost chat-confirm-btn"
                        onClick={() => {
                          setDeletingId(null);
                          onDelete(workspace.id);
                        }}
                      >
                        Delete
                      </button>
                      <button
                        type="button"
                        className="btn btn-ghost chat-confirm-btn"
                        onClick={() => setDeletingId(null)}
                      >
                        Keep
                      </button>
                    </>
                  ) : (
                    <>
                  <CubeIcon size={16} />
                  {renaming ? (
                    <input
                      ref={renameRef}
                      className="chat-rename-input"
                      value={renameDraft}
                      onChange={(e) => setRenameDraft(e.target.value)}
                      onKeyDown={(e) => {
                        // Enter/Escape confirming an IME composition
                        // belong to the composition, not the rename.
                        if (e.nativeEvent.isComposing) return;
                        if (e.key === "Enter") commitRename();
                        if (e.key === "Escape") setRenamingId(null);
                      }}
                      onBlur={commitRename}
                      aria-label="Chat name"
                    />
                  ) : (
                    <>
                      <button
                        type="button"
                        className="chat-row-main"
                        aria-current={active ? "page" : undefined}
                        onClick={() => {
                          const target = resolveChatSelection(workspaces, workspace.id);
                          if (target) {
                            // Move focus out of the row before the
                            // drawer hides it; New chats instead move
                            // focus to the composer via goHome.
                            if (chatsOpen) chatsButtonRef.current?.focus();
                            setChatsOpen(false);
                            onSelect(target);
                          }
                        }}
                      >
                        <span className="chat-row-title">{workspace.title}</span>
                      </button>
                      {workspace.id === currentId && currentStatus ? (
                        <span
                          className={`chat-row-status tone-${currentStatusTone}`}
                          aria-label={`Status: ${currentStatus}`}
                        >
                          {currentStatus}
                        </span>
                      ) : null}
                      <button
                        type="button"
                        className="icon-btn chat-rename-btn"
                        aria-label={`Rename ${workspace.title}`}
                        onClick={() => {
                          setRenamingId(workspace.id);
                          setRenameDraft(workspace.title);
                        }}
                      >
                        <PencilIcon size={14} />
                      </button>
                      <button
                        type="button"
                        className="icon-btn chat-delete-btn"
                        aria-label={`Delete ${workspace.title}`}
                        title="Delete chat"
                        onClick={() => {
                          setRenamingId(null);
                          setDeletingId(workspace.id);
                        }}
                      >
                        <TrashIcon size={14} />
                      </button>
                    </>
                  )}
                    </>
                  )}
                </div>
              );
            })
              )}
            </>
          )}
        </div>
      </div>
    </div>
  );
}

export default memo(Sidebar);

import { useT } from "@/modules/i18n";
import { Button } from "@/components/ui/button";
import {
  ContextMenu,
  ContextMenuContent,
  ContextMenuItem,
  ContextMenuSeparator,
  ContextMenuShortcut,
  ContextMenuTrigger,
} from "@/components/ui/context-menu";
import {
  FileAddIcon,
  Folder01Icon,
  FolderAddIcon,
  Refresh01Icon,
  Search01Icon,
} from "@hugeicons/core-free-icons";
import { HugeiconsIcon } from "@hugeicons/react";
import { useVirtualizer } from "@tanstack/react-virtual";
import {
  forwardRef,
  memo,
  useCallback,
  useEffect,
  useImperativeHandle,
  useLayoutEffect,
  useMemo,
  useRef,
  useState,
} from "react";
import { IS_MAC } from "@/lib/platform";
import { cn } from "@/lib/utils";
import { ExplorerSearch, type ExplorerSearchHandle } from "./ExplorerSearch";
import {
  EntryRow,
  PendingRow,
  StatusRow,
  type RowActions,
  type SelectModifiers,
} from "./TreeRow";
import { InlineInput } from "./InlineInput";
import {
  copyPathToClipboard,
  copyToClipboard,
  relativePath,
  revealInFinder,
} from "./lib/contextActions";
import { agentOpenActions } from "./lib/agentActions";
import { FileIcon, FolderIcon } from "./FileIcon";
import { invoke } from "@tauri-apps/api/core";
import { toast } from "sonner";
import {
  type CopyResult,
  isPasteShortcut,
  pasteClipboardFiles,
  pasteTargetDir,
  parentDir as parentOf,
  reportCopyFailures,
} from "./lib/clipboardPaste";
import { useWorkspaceEnvStore } from "@/modules/workspace";
import { AgentIcon } from "@/modules/launcher/lib/agentIcon";
import type { AgentTool } from "@/modules/launcher/lib/types";
import { COMPACT_CONTENT, COMPACT_ITEM } from "./lib/menuItemClass";
import { useExplorerDnd } from "./lib/useExplorerDnd";
import { DropConflictDialog } from "./DropConflictDialog";
import { useExplorerFileDrop } from "./lib/useExplorerFileDrop";
import { useFileTree } from "./lib/useFileTree";
import { useGitStatus } from "./lib/useGitStatus";
import type { GitStatusCode } from "./lib/gitStatusUtils";
import { useGlobalShortcuts } from "@/modules/shortcuts";
import { usePreferencesStore } from "@/modules/settings/preferences";
import type { GitStatusSnapshot } from "@/lib/native";
import type { TerminalPathDropTarget } from "@/modules/terminal";

export type FileExplorerHandle = {
  focus: () => void;
  isFocused: () => boolean;
  focusSearch: () => void;
};

type Props = {
  rootPath: string | null;
  activeFilePath?: string | null;
  onOpenFile: (path: string, pin?: boolean) => void;
  onPathRenamed?: (from: string, to: string) => void;
  onPathsDeleted?: (paths: string[]) => void;
  canReplacePath?: (path: string) => boolean;
  onRevealInTerminal?: (path: string) => void;
  onOpenInSourceControl?: (path: string) => void;
  onOpenGitHistory?: (path: string) => void;
  /**
   * Start a session with an agent in a folder, with that folder as its directory. Left out, the
   * menu draws no such entries at all - a surface with no way to start one offers none.
   */
  onOpenWithAgent?: (path: string, tool: AgentTool) => void;
  pathDropTarget?: TerminalPathDropTarget;
  gitStatus?: GitStatusSnapshot | null;
  /**
   * The explorer is on screen (default true). It stays mounted when the sidebar
   * collapses to keep its tree and selection, but while hidden it holds no fs
   * watchers or drop listener and does no reloads; showing it resyncs once.
   */
  visible?: boolean;
};

type Row =
  | {
      kind: "entry";
      key: string;
      path: string;
      name: string;
      isDir: boolean;
      isExpanded: boolean;
      depth: number;
      gitignored: boolean;
      gitStatusCode: GitStatusCode | null;
    }
  | {
      kind: "rename";
      key: string;
      path: string;
      name: string;
      isDir: boolean;
      depth: number;
      gitignored: boolean;
      gitStatusCode: GitStatusCode | null;
    }
  | { kind: "pending"; key: string; depth: number; pendingKind: "file" | "dir" }
  | {
      kind: "status";
      key: string;
      depth: number;
      tone: "muted" | "error";
      message: string;
    };

const ROW_HEIGHT = 24;
const PASTE_HINT = IS_MAC ? "⌘V" : "Ctrl+V";
const OVERSCAN = 8;

function basename(path: string): string {
  const parts = path.split(/[\\/]/).filter(Boolean);
  return parts.length ? parts[parts.length - 1] : path;
}

function buildRows(
  rootPath: string,
  tree: ReturnType<typeof useFileTree>,
  lookup: (path: string) => GitStatusCode | null,
  loadingLabel: string,
): { rows: Row[]; entryIndexByPath: Map<string, number> } {
  const rows: Row[] = [];
  const entryIndexByPath = new Map<string, number>();

  const walk = (parent: string, depth: number, parentIgnored: boolean) => {
    const node = tree.nodes[parent];
    if (node?.status !== "loaded") return;
    for (const entry of node.entries) {
      const path = tree.joinPath(parent, entry.name);
      const isDir = entry.kind === "dir";
      const expanded = isDir && tree.expanded.has(path);
      const isRenaming = tree.renaming === path;
      const gitignored = parentIgnored || entry.gitignored;
      const gitStatusCode = gitignored ? null : lookup(path);
      if (isRenaming) {
        rows.push({
          kind: "rename",
          key: `rename:${path}`,
          path,
          name: entry.name,
          isDir,
          depth,
          gitignored,
          gitStatusCode,
        });
      } else {
        entryIndexByPath.set(path, rows.length);
        rows.push({
          kind: "entry",
          key: path,
          path,
          name: entry.name,
          isDir,
          isExpanded: expanded,
          depth,
          gitignored,
          gitStatusCode,
        });
      }
      if (isDir && expanded) {
        const child = tree.nodes[path];
        if (tree.pendingCreate?.parentPath === path) {
          rows.push({
            kind: "pending",
            key: `pending:${path}`,
            depth: depth + 1,
            pendingKind: tree.pendingCreate.kind,
          });
        }
        if (child?.status === "loading") {
          rows.push({
            kind: "status",
            key: `loading:${path}`,
            depth: depth + 1,
            tone: "muted",
            message: loadingLabel,
          });
        } else if (child?.status === "error") {
          rows.push({
            kind: "status",
            key: `error:${path}`,
            depth: depth + 1,
            tone: "error",
            message: child.message,
          });
        } else if (child?.status === "loaded") {
          walk(path, depth + 1, gitignored);
        }
      }
    }
  };

  walk(rootPath, 0, false);
  return { rows, entryIndexByPath };
}

export const FileExplorer = memo(
  forwardRef<FileExplorerHandle, Props>(function FileExplorer(
    {
      rootPath,
      activeFilePath,
      onOpenFile,
      onPathRenamed,
      onPathsDeleted,
      canReplacePath,
      onRevealInTerminal,
      onOpenInSourceControl,
      onOpenGitHistory,
      onOpenWithAgent,
      pathDropTarget,
      gitStatus,
      visible = true,
    },
    ref,
  ) {
    const t = useT();
    const revealLabel = IS_MAC
      ? t("explorer.revealFinder")
      : t("explorer.revealManager");
    // Resolved to a string so `buildRows` (and the memo below) take the
    // translated label as plain input rather than a lookup function.
    const loadingLabel = t("explorer.loading");
    const tree = useFileTree(rootPath, {
      onPathRenamed,
      onPathsDeleted,
      canReplacePath,
      active: visible,
    });
    const gitDecorations = usePreferencesStore((s) => s.explorerGitDecorations);
    const { lookup: lookupGitStatus } = useGitStatus(
      rootPath,
      gitDecorations ? gitStatus : null,
      gitDecorations,
    );
    const [selectedPaths, setSelectedPaths] = useState<Set<string>>(
      () => new Set(),
    );
    const [anchorPath, setAnchorPath] = useState<string | null>(null);
    const workspace = useWorkspaceEnvStore((s) => s.env);
    const pasteBusyRef = useRef(false);
    const pasteScopeRef = useRef({ rootPath, workspace });
    const [pastedSelection, setPastedSelection] = useState<{
      scope: typeof pasteScopeRef.current;
      paths: string[];
    } | null>(null);
    useLayoutEffect(() => {
      pasteScopeRef.current = { rootPath, workspace };
      return () => {
        pasteScopeRef.current = { rootPath: null, workspace };
      };
    }, [rootPath, workspace]);
    const selectedPathsRef = useRef(selectedPaths);
    useLayoutEffect(() => {
      selectedPathsRef.current = selectedPaths;
    }, [selectedPaths]);
    const anchorPathRef = useRef(anchorPath);
    useLayoutEffect(() => {
      anchorPathRef.current = anchorPath;
    }, [anchorPath]);
    const [isSearchOpen, setIsSearchOpen] = useState(false);
    const [isSearchActive, setIsSearchActive] = useState(false);
    const searchRef = useRef<ExplorerSearchHandle>(null);
    const containerRef = useRef<HTMLDivElement>(null);
    const scrollRef = useRef<HTMLDivElement>(null);

    // biome-ignore lint/correctness/useExhaustiveDependencies: tree is deliberately replaced by the fields buildRows reads, and listing it would rebuild every row on any unrelated tree change
    const { rows, entryIndexByPath } = useMemo(() => {
      if (!rootPath)
        return {
          rows: [] as Row[],
          entryIndexByPath: new Map<string, number>(),
        };
      return buildRows(rootPath, tree, lookupGitStatus, loadingLabel);
      // `tree` is intentionally omitted: its identity changes every render, but
      // the listed fields are the only inputs buildRows actually reads.
      // eslint-disable-next-line react-hooks/exhaustive-deps
    }, [
      rootPath,
      tree.nodes,
      tree.expanded,
      tree.renaming,
      tree.pendingCreate,
      lookupGitStatus,
      loadingLabel,
    ]);

    const rowActions = useMemo<RowActions>(
      () => ({
        toggle: tree.toggle,
        beginRename: tree.beginRename,
        commitRename: tree.commitRename,
        cancelRename: tree.cancelRename,
      }),
      [tree.toggle, tree.beginRename, tree.commitRename, tree.cancelRename],
    );
    const renameInProgress =
      tree.renaming !== null || tree.pendingCreate !== null;

    const [menuTarget, setMenuTarget] = useState<{
      path: string;
      name: string;
      isDir: boolean;
    } | null>(null);
    const [deleteConfirm, setDeleteConfirm] = useState(false);
    const [menuIsBatch, setMenuIsBatch] = useState(false);
    // Bumped on every right-click so the menu content remounts and the popper
    // re-anchors to the new cursor (floating-ui won't reposition on an anchor
    // change alone, only on scroll/resize).
    const [menuNonce, setMenuNonce] = useState(0);
    /**
     * The names a drop would replace, while the question is on screen.
     *
     * Held as state so the dialog can render, and paired with the resolver of the promise the drop
     * is waiting on: the drop cannot continue until this is answered, and dismissing answers "skip".
     */
    const [dropConflict, setDropConflict] = useState<{
      names: readonly string[];
      resolve: (choice: "replace" | "skip" | null) => void;
    } | null>(null);
    const askConflict = useCallback(
      (names: readonly string[]) =>
        new Promise<"replace" | "skip" | null>((resolve) => {
          setDropConflict({ names, resolve });
        }),
      [],
    );
    const answerConflict = useCallback(
      (choice: "replace" | "skip" | null) => {
        setDropConflict((current) => {
          current?.resolve(choice);
          return null;
        });
      },
      [],
    );

    // The agents this folder can be handed to. Built here rather than inside the menu so the
    // separator under them is drawn only when there are any, and so anything that is not a folder
    // gets none: an agent opens a project directory, so a file has nothing to hand it.
    const agentEntries = useMemo(() => {
      if (!menuTarget?.isDir) return [];
      return agentOpenActions(
        t,
        onOpenWithAgent
          ? (tool: AgentTool) => onOpenWithAgent(menuTarget.path, tool)
          : undefined,
      );
    }, [menuTarget, onOpenWithAgent, t]);

    const entryPaths = useMemo<string[]>(() => {
      const out: string[] = [];
      for (const row of rows) if (row.kind === "entry") out.push(row.path);
      return out;
    }, [rows]);
    const entryPathsRef = useRef(entryPaths);
    useLayoutEffect(() => {
      entryPathsRef.current = entryPaths;
    }, [entryPaths]);

    const collapseSelectionTo = useCallback((path: string) => {
      setSelectedPaths(new Set([path]));
      setAnchorPath(path);
    }, []);

    const getSelectedPaths = useCallback(() => selectedPathsRef.current, []);

    // Stable identity (reads fresh state off refs) so the memoized EntryRow
    // doesn't re-render on every selection change.
    const handleEntrySelect = useCallback(
      (path: string, modifiers: SelectModifiers) => {
        if (modifiers.shift) {
          const paths = entryPathsRef.current;
          const anchor = anchorPathRef.current ?? path;
          const anchorIdx = paths.indexOf(anchor);
          const idx = paths.indexOf(path);
          if (anchorIdx === -1 || idx === -1) {
            collapseSelectionTo(path);
            return;
          }
          const [lo, hi] =
            anchorIdx <= idx ? [anchorIdx, idx] : [idx, anchorIdx];
          setSelectedPaths(new Set(paths.slice(lo, hi + 1)));
          if (anchorPathRef.current === null) setAnchorPath(anchor);
          return;
        }
        if (modifiers.mod) {
          setSelectedPaths((curr) => {
            const next = new Set(curr);
            if (next.has(path)) next.delete(path);
            else next.add(path);
            return next;
          });
          setAnchorPath(path);
          return;
        }
        collapseSelectionTo(path);
      },
      [collapseSelectionTo],
    );

    const isDirAt = useCallback(
      (path: string): boolean | undefined => {
        const idx = entryIndexByPath.get(path);
        const row = idx !== undefined ? rows[idx] : undefined;
        return row?.kind === "entry" ? row.isDir : undefined;
      },
      [entryIndexByPath, rows],
    );
    const copyPaths = useCallback(
      async (sources: string[], toDir: string) => {
        if (!rootPath || sources.length === 0) return;
        try {
          const result = await invoke<CopyResult>("fs_copy", {
            sources,
            destDir: toDir,
            root: rootPath,
            workspace,
            renameOnConflict: true,
          });
          reportCopyFailures(result, t);
          if (result.created.length > 0) await tree.refresh(toDir, true);
        } catch (error) {
          toast.error(String(error));
        }
      },
      [rootPath, workspace, tree.refresh, t],
    );

    const dnd = useExplorerDnd({
      rootPath: rootPath ?? "",
      isDir: isDirAt,
      onMove: tree.movePaths,
      onCopy: copyPaths,
      getSelectedPaths,
      collapseSelectionTo,
      pathDropTarget,
      // Out of the explorer: the platform takes the drag, so a release on the desktop is a real
      // drop there instead of a gesture that ended nowhere.
      onDragOut: (paths) => {
        void invoke("fs_start_drag", { paths }).catch((error) =>
          toast.error(t("explorer.dragOutFailed", { error: String(error) })),
        );
      },
    });

    const fileDrop = useExplorerFileDrop({
      rootPath,
      enabled: visible,
      askConflict,
      isDir: isDirAt,
      onCopied: tree.refresh,
    });

    const dropTargetDir = dnd.dropTargetDir ?? fileDrop.externalTargetDir;
    const rootIsDropTarget =
      dropTargetDir != null && dropTargetDir === rootPath;
    useEffect(() => {
      if (!dropTargetDir || dropTargetDir === rootPath) return;
      if (tree.expanded.has(dropTargetDir)) return;
      const id = window.setTimeout(() => tree.expand(dropTargetDir), 700);
      return () => window.clearTimeout(id);
    }, [dropTargetDir, rootPath, tree.expanded, tree.expand]);

    const pasteInto = useCallback(
      async (destDir: string) => {
        if (!rootPath || pasteBusyRef.current) return;
        pasteBusyRef.current = true;
        const scope = pasteScopeRef.current;
        const isCurrent = () => pasteScopeRef.current === scope;
        try {
          const paths = await pasteClipboardFiles(destDir, {
            root: rootPath,
            workspace,
            isCurrent,
            refresh: (path) => tree.refresh(path, true),
            t,
          });
          if (isCurrent() && paths.length > 0)
            setPastedSelection({ scope, paths });
        } finally {
          pasteBusyRef.current = false;
        }
      },
      [rootPath, workspace, tree.refresh, t],
    );

    useEffect(() => {
      if (pastedSelection) {
        setPastedSelection(null);
        if (pastedSelection.scope === pasteScopeRef.current) {
          const visible = pastedSelection.paths.filter((path) =>
            entryIndexByPath.has(path),
          );
          setSelectedPaths(new Set(visible));
          setAnchorPath(visible[visible.length - 1] ?? null);
          return;
        }
      }
      setSelectedPaths((curr) => {
        let changed = false;
        const next = new Set(curr);
        for (const p of curr) {
          if (!entryIndexByPath.has(p)) {
            next.delete(p);
            changed = true;
          }
        }
        return changed ? next : curr;
      });
      if (anchorPath && !entryIndexByPath.has(anchorPath)) setAnchorPath(null);
    }, [entryIndexByPath, anchorPath, pastedSelection]);

    const virtualizer = useVirtualizer({
      count: rows.length,
      getScrollElement: () => scrollRef.current,
      estimateSize: () => ROW_HEIGHT,
      overscan: OVERSCAN,
      getItemKey: (index) => rows[index]?.key ?? index,
    });

    const scrollEntryIntoView = useCallback(
      (path: string) => {
        const index = entryIndexByPath.get(path);
        if (index === undefined) return;
        virtualizer.scrollToIndex(index, { align: "auto" });
      },
      [entryIndexByPath, virtualizer],
    );

    const lastSyncedActivePathRef = useRef<string | null>(null);
    useEffect(() => {
      if (
        !activeFilePath ||
        activeFilePath === lastSyncedActivePathRef.current
      ) {
        return;
      }
      if (!entryIndexByPath.has(activeFilePath)) return;
      lastSyncedActivePathRef.current = activeFilePath;
      collapseSelectionTo(activeFilePath);
      requestAnimationFrame(() => scrollEntryIntoView(activeFilePath));
    }, [
      activeFilePath,
      entryIndexByPath,
      scrollEntryIntoView,
      collapseSelectionTo,
    ]);

    useImperativeHandle(
      ref,
      () => ({
        focus: () => {
          containerRef.current?.focus();
          if (selectedPathsRef.current.size === 0 && entryPaths.length > 0) {
            const first = entryPaths[0];
            collapseSelectionTo(first);
            requestAnimationFrame(() => scrollEntryIntoView(first));
          }
        },
        isFocused: () => {
          const c = containerRef.current;
          if (!c) return false;
          const active = document.activeElement;
          return active instanceof Node && c.contains(active);
        },
        focusSearch: () => {
          setIsSearchOpen(true);
          searchRef.current?.focus();
        },
      }),
      [entryPaths, scrollEntryIntoView, collapseSelectionTo],
    );

    useGlobalShortcuts({
      "explorer.search": () => {
        if (searchRef.current?.isFocused()) {
          setIsSearchOpen(false);
          return;
        }
        setIsSearchOpen(true);
        searchRef.current?.focus();
      },
    });

    if (!rootPath) {
      return (
        <div className="flex h-full flex-col items-center justify-center gap-2 p-6 text-center">
          <HugeiconsIcon
            icon={Folder01Icon}
            size={24}
            strokeWidth={1.5}
            className="text-muted-foreground"
          />
          <div className="text-xs text-muted-foreground">
            {t("explorer.noCurrentDirectory")}
          </div>
        </div>
      );
    }

    const root = tree.nodes[rootPath];
    const pendingAtRoot =
      tree.pendingCreate?.parentPath === rootPath ? tree.pendingCreate : null;

    const handleKeyDown = (e: React.KeyboardEvent<HTMLDivElement>) => {
      if (tree.renaming || tree.pendingCreate || isSearchOpen) return;
      const target = e.target as HTMLElement;
      if (
        target.tagName === "INPUT" ||
        target.tagName === "TEXTAREA" ||
        target.isContentEditable
      )
        return;

      if (isPasteShortcut(e, IS_MAC)) {
        e.preventDefault();
        void pasteInto(pasteTargetDir(anchorPath, isDirAt, rootPath));
        return;
      }

      if (entryPaths.length === 0) return;

      if (e.key === "Escape" && selectedPaths.size > 1) {
        e.preventDefault();
        collapseSelectionTo(anchorPath ?? entryPaths[0]);
        return;
      }

      const currentIdx = anchorPath ? entryPaths.indexOf(anchorPath) : -1;
      const move = (next: number) => {
        const clamped = Math.max(0, Math.min(entryPaths.length - 1, next));
        const path = entryPaths[clamped];
        collapseSelectionTo(path);
        requestAnimationFrame(() => scrollEntryIntoView(path));
      };

      switch (e.key) {
        case "ArrowDown":
          e.preventDefault();
          move(currentIdx < 0 ? 0 : currentIdx + 1);
          break;
        case "ArrowUp":
          e.preventDefault();
          move(currentIdx < 0 ? entryPaths.length - 1 : currentIdx - 1);
          break;
        case "ArrowRight": {
          if (currentIdx < 0) return;
          e.preventDefault();
          const path = entryPaths[currentIdx];
          const idx = entryIndexByPath.get(path);
          if (idx === undefined) break;
          const row = rows[idx];
          if (row.kind !== "entry") break;
          if (row.isDir) {
            if (!row.isExpanded) tree.toggle(row.path);
            else move(currentIdx + 1);
          }
          break;
        }
        case "ArrowLeft": {
          if (currentIdx < 0) return;
          e.preventDefault();
          const path = entryPaths[currentIdx];
          const idx = entryIndexByPath.get(path);
          if (idx === undefined) break;
          const row = rows[idx];
          if (row.kind !== "entry") break;
          if (row.isDir && row.isExpanded) {
            tree.toggle(row.path);
          } else {
            const parent = row.path.slice(0, row.path.lastIndexOf("/"));
            if (parent && parent !== rootPath) collapseSelectionTo(parent);
          }
          break;
        }
        case "Enter": {
          if (currentIdx < 0) return;
          e.preventDefault();
          const path = entryPaths[currentIdx];
          const idx = entryIndexByPath.get(path);
          if (idx === undefined) break;
          const row = rows[idx];
          if (row.kind !== "entry") break;
          if (row.isDir) tree.toggle(row.path);
          else onOpenFile(row.path);
          break;
        }
      }
    };

    const renderRow = (row: Row) => {
      switch (row.kind) {
        case "entry":
        case "rename": {
          return (
            <EntryRow
              path={row.path}
              name={row.name}
              isDir={row.isDir}
              isExpanded={row.kind === "entry" ? row.isExpanded : false}
              depth={row.depth}
              actions={rowActions}
              renameInProgress={renameInProgress}
              isSelected={selectedPaths.has(row.path)}
              isRenaming={row.kind === "rename"}
              isDropTarget={dropTargetDir === row.path}
              multiSelectActive={selectedPaths.size > 1}
              onOpenFile={onOpenFile}
              onSelectPath={handleEntrySelect}
              gitStatusCode={row.gitStatusCode}
              gitignored={gitDecorations && row.gitignored}
            />
          );
        }
        case "pending":
          return (
            <PendingRow
              depth={row.depth}
              kind={row.pendingKind}
              onCommit={tree.commitCreate}
              onCancel={tree.cancelCreate}
            />
          );
        case "status":
          return (
            <StatusRow
              depth={row.depth}
              message={row.message}
              tone={row.tone}
            />
          );
      }
    };

    return (
      // biome-ignore lint/a11y/noStaticElementInteractions: the container is the focus target for the file list key handler, so a role here would claim a tree that the rows do not implement
      <div
        ref={containerRef}
        className="flex h-full flex-col outline-none"
        // biome-ignore lint/a11y/noNoninteractiveTabindex: the container has to stay focusable or the arrow key handler never receives an event
        tabIndex={0}
        onKeyDown={handleKeyDown}
      >
        <div
          // The header sits outside the scroll area but is still part of the
          // root: dropping on it moves to the root when the folder rows are
          // scrolled away or the wanted parent is the root itself.
          data-explorer-drop=""
          className={cn(
            "flex h-8 shrink-0 items-center gap-1 border-b border-border/60 px-2",
            rootIsDropTarget && "bg-primary/10",
          )}
        >
          <span
            className="flex flex-1 items-center truncate text-xs font-medium text-foreground/80"
            title={rootPath}
          >
            <FolderIcon
              name={basename(rootPath)}
              height={15}
              width={15}
              className="mx-1.5"
            />
            {basename(rootPath)}
          </span>

          <Button
            variant="ghost"
            size="icon"
            className="size-6 text-muted-foreground hover:text-foreground"
            onClick={() => setIsSearchOpen((v) => !v)}
            title={t("explorer.searchFiles")}
            aria-label={t("explorer.searchFiles")}
          >
            <HugeiconsIcon icon={Search01Icon} size={13} strokeWidth={2} />
          </Button>

          <Button
            variant="ghost"
            size="icon"
            className="size-6 text-muted-foreground hover:text-foreground"
            onClick={() => tree.beginCreate(rootPath, "file")}
            title={t("explorer.newFile")}
          >
            <HugeiconsIcon icon={FileAddIcon} size={13} strokeWidth={2} />
          </Button>
          <Button
            variant="ghost"
            size="icon"
            className="size-6 text-muted-foreground hover:text-foreground"
            onClick={() => tree.beginCreate(rootPath, "dir")}
            title={t("explorer.newFolder")}
          >
            <HugeiconsIcon icon={FolderAddIcon} size={13} strokeWidth={2} />
          </Button>
          <Button
            variant="ghost"
            size="icon"
            className="size-6 text-muted-foreground hover:text-foreground"
            onClick={() => tree.refresh(rootPath)}
            title={t("explorer.refresh")}
          >
            <HugeiconsIcon icon={Refresh01Icon} size={12} strokeWidth={2} />
          </Button>
        </div>

        <ExplorerSearch
          ref={searchRef}
          rootPath={rootPath}
          onOpenFile={onOpenFile}
          open={isSearchOpen}
          onRequestClose={() => setIsSearchOpen(false)}
          onActiveChange={setIsSearchActive}
          onRevealInTerminal={onRevealInTerminal}
          onOpenInSourceControl={onOpenInSourceControl}
          onOpenGitHistory={onOpenGitHistory}
        />

        {!isSearchActive ? (
          <ContextMenu
            onOpenChange={(open) => {
              if (!open) setDeleteConfirm(false);
            }}
          >
            <ContextMenuTrigger asChild>
              <div
                ref={scrollRef}
                data-explorer-drop=""
                className={cn(
                  "min-h-0 min-w-0 flex-1 overflow-y-auto overflow-x-hidden [scrollbar-gutter:stable]",
                  rootIsDropTarget &&
                    "rounded-sm ring-1 ring-inset ring-primary/50",
                )}
                onPointerDown={dnd.onPointerDown}
                onClickCapture={dnd.onClickCapture}
                onContextMenuCapture={(e) => {
                  const el = (e.target as HTMLElement).closest<HTMLElement>(
                    "[data-fs-path]",
                  );
                  const path = el?.getAttribute("data-fs-path") ?? null;
                  const idx =
                    path != null ? entryIndexByPath.get(path) : undefined;
                  const row = idx !== undefined ? rows[idx] : undefined;
                  if (row && row.kind === "entry") {
                    const sel = selectedPathsRef.current;
                    const isBatch = sel.has(row.path) && sel.size > 1;
                    if (!isBatch) collapseSelectionTo(row.path);
                    setMenuIsBatch(isBatch);
                    setMenuTarget({
                      path: row.path,
                      name: row.name,
                      isDir: row.isDir,
                    });
                  } else {
                    setMenuIsBatch(false);
                    setMenuTarget(null);
                  }
                  setDeleteConfirm(false);
                  setMenuNonce((n) => n + 1);
                }}
              >
                {pendingAtRoot ? (
                  <div
                    className="flex h-6 w-full min-w-0 items-center gap-2 px-1.5 text-[13px]"
                    style={{ paddingLeft: 6 }}
                  >
                    <span className="size-3.5 shrink-0" />
                    {pendingAtRoot.kind === "dir" ? (
                      <FolderIcon
                        name=""
                        className="size-4 shrink-0 opacity-70"
                      />
                    ) : (
                      <FileIcon
                        name="untitled"
                        className="size-4 shrink-0 opacity-70"
                      />
                    )}
                    <InlineInput
                      initial=""
                      placeholder={
                        pendingAtRoot.kind === "dir"
                          ? t("explorer.newFolder")
                          : t("explorer.newFile")
                      }
                      onCommit={tree.commitCreate}
                      onCancel={tree.cancelCreate}
                    />
                  </div>
                ) : null}
                {root?.status === "loading" && (
                  <div className="px-3 py-2 text-[11px] text-muted-foreground">
                    {loadingLabel}
                  </div>
                )}
                {root?.status === "error" && (
                  <div className="px-3 py-2 text-[11px] text-destructive">
                    {root.message}
                  </div>
                )}
                {root?.status === "loaded" ? (
                  <div
                    style={{
                      height: virtualizer.getTotalSize(),
                      position: "relative",
                      width: "100%",
                    }}
                  >
                    {virtualizer.getVirtualItems().map((virtualRow) => {
                      const row = rows[virtualRow.index];
                      if (!row) return null;
                      return (
                        <div
                          key={virtualRow.key}
                          data-virtual-row-index={virtualRow.index}
                          style={{
                            position: "absolute",
                            top: 0,
                            left: 0,
                            width: "100%",
                            height: virtualRow.size,
                            transform: `translateY(${virtualRow.start}px)`,
                          }}
                        >
                          {renderRow(row)}
                        </div>
                      );
                    })}
                  </div>
                ) : null}
              </div>
            </ContextMenuTrigger>
            <ContextMenuContent
              key={menuNonce}
              className={COMPACT_CONTENT}
              onCloseAutoFocus={(e) => {
                if (tree.renaming || tree.pendingCreate) e.preventDefault();
              }}
            >
              {menuTarget && menuIsBatch ? (
                <ContextMenuItem
                  className={COMPACT_ITEM}
                  variant="destructive"
                  onSelect={(e) => {
                    if (deleteConfirm) {
                      void tree.deletePaths([...selectedPathsRef.current]);
                    } else {
                      // Keep the menu open on the first click so the user
                      // can confirm; let it close normally on the second.
                      e.preventDefault();
                      setDeleteConfirm(true);
                    }
                  }}
                >
                  {deleteConfirm
                    ? t("explorer.clickToConfirm")
                    : t("explorer.deleteItems", { count: selectedPaths.size })}
                </ContextMenuItem>
              ) : menuTarget ? (
                <>
                  {/* The agents first, as one row of icons: the same shape the local project row
                      offers them in and built from the same table, so the two surfaces cannot
                      drift apart. Only for a folder - an agent's session is a project directory. */}
                  {agentEntries.length > 0 ? (
                    <>
                      {/* One row of icons, and it is a row of this menu: no vertical padding of its
                          own, since each item carries the menu's own item padding. Padding on both
                          the wrapper and the items made this row taller than every entry under it. */}
                      <div className="flex items-center gap-1 px-1">
                        {agentEntries.map((action) => (
                          <ContextMenuItem
                            key={action.tool}
                            onSelect={action.onSelect}
                            title={action.label}
                            aria-label={action.label}
                            className="justify-center px-2 py-1.5"
                          >
                            <AgentIcon agent={action.tool} size={14} />
                          </ContextMenuItem>
                        ))}
                      </div>
                      <ContextMenuSeparator />
                    </>
                  ) : null}
                  {!menuTarget.isDir && (
                    <ContextMenuItem
                      className={COMPACT_ITEM}
                      onSelect={() => onOpenFile(menuTarget.path, true)}
                    >
                      {t("explorer.open")}
                    </ContextMenuItem>
                  )}
                  {menuTarget.isDir && onRevealInTerminal && (
                    <ContextMenuItem
                      className={COMPACT_ITEM}
                      onSelect={() => onRevealInTerminal(menuTarget.path)}
                    >
                      {t("explorer.openInTerminal")}
                    </ContextMenuItem>
                  )}
                  {menuTarget.isDir && onOpenInSourceControl && (
                    <ContextMenuItem
                      className={COMPACT_ITEM}
                      onSelect={() => onOpenInSourceControl(menuTarget.path)}
                    >
                      {t("explorer.openInSourceControl")}
                    </ContextMenuItem>
                  )}
                  {menuTarget.isDir && onOpenGitHistory && (
                    <ContextMenuItem
                      className={COMPACT_ITEM}
                      onSelect={() => onOpenGitHistory(menuTarget.path)}
                    >
                      {t("explorer.openGitHistory")}
                    </ContextMenuItem>
                  )}
                  <ContextMenuItem
                    className={COMPACT_ITEM}
                    onSelect={() => void revealInFinder(menuTarget.path)}
                  >
                    {revealLabel}
                  </ContextMenuItem>
                  <ContextMenuSeparator />
                  <ContextMenuItem
                    className={COMPACT_ITEM}
                    onSelect={() =>
                      tree.beginCreate(
                        menuTarget.isDir
                          ? menuTarget.path
                          : parentOf(menuTarget.path, rootPath),
                        "file",
                      )
                    }
                  >
                    {t("explorer.newFile")}
                  </ContextMenuItem>
                  <ContextMenuItem
                    className={COMPACT_ITEM}
                    onSelect={() =>
                      tree.beginCreate(
                        menuTarget.isDir
                          ? menuTarget.path
                          : parentOf(menuTarget.path, rootPath),
                        "dir",
                      )
                    }
                  >
                    {t("explorer.newFolder")}
                  </ContextMenuItem>
                  <ContextMenuItem
                    className={COMPACT_ITEM}
                    onSelect={() =>
                      void pasteInto(
                        menuTarget.isDir
                          ? menuTarget.path
                          : parentOf(menuTarget.path, rootPath),
                      )
                    }
                  >
                    {t("explorer.paste")}
                    <ContextMenuShortcut>{PASTE_HINT}</ContextMenuShortcut>
                  </ContextMenuItem>
                  <ContextMenuSeparator />
                  <ContextMenuItem
                    className={COMPACT_ITEM}
                    onSelect={() => void copyPathToClipboard(menuTarget.path)}
                  >
                    {t("explorer.copyPath")}
                  </ContextMenuItem>
                  <ContextMenuItem
                    className={COMPACT_ITEM}
                    onSelect={() =>
                      void copyToClipboard(
                        relativePath(rootPath, menuTarget.path),
                      )
                    }
                  >
                    {t("explorer.copyRelativePath")}
                  </ContextMenuItem>
                  <ContextMenuSeparator />
                  <ContextMenuItem
                    className={COMPACT_ITEM}
                    variant="destructive"
                    onSelect={(e) => {
                      if (deleteConfirm) {
                        void tree.deletePath(menuTarget.path);
                      } else {
                        // Keep the menu open on the first click so the user
                        // can confirm; let it close normally on the second.
                        e.preventDefault();
                        setDeleteConfirm(true);
                      }
                    }}
                  >
                    {deleteConfirm
                      ? t("explorer.clickToConfirm")
                      : t("explorer.delete")}
                  </ContextMenuItem>
                </>
              ) : (
                <>
                  {onRevealInTerminal && (
                    <ContextMenuItem
                      className={COMPACT_ITEM}
                      onSelect={() => onRevealInTerminal(rootPath)}
                    >
                      {t("explorer.openInTerminal")}
                    </ContextMenuItem>
                  )}
                  {onOpenInSourceControl && (
                    <ContextMenuItem
                      className={COMPACT_ITEM}
                      onSelect={() => onOpenInSourceControl(rootPath)}
                    >
                      {t("explorer.openInSourceControl")}
                    </ContextMenuItem>
                  )}
                  {onOpenGitHistory && (
                    <ContextMenuItem
                      className={COMPACT_ITEM}
                      onSelect={() => onOpenGitHistory(rootPath)}
                    >
                      {t("explorer.openGitHistory")}
                    </ContextMenuItem>
                  )}
                  <ContextMenuItem
                    className={COMPACT_ITEM}
                    onSelect={() => void revealInFinder(rootPath)}
                  >
                    {revealLabel}
                  </ContextMenuItem>
                  <ContextMenuSeparator />
                  <ContextMenuItem
                    className={COMPACT_ITEM}
                    onSelect={() => tree.beginCreate(rootPath, "file")}
                  >
                    {t("explorer.newFile")}
                  </ContextMenuItem>
                  <ContextMenuItem
                    className={COMPACT_ITEM}
                    onSelect={() => tree.beginCreate(rootPath, "dir")}
                  >
                    {t("explorer.newFolder")}
                  </ContextMenuItem>
                  <ContextMenuItem
                    className={COMPACT_ITEM}
                    onSelect={() => void pasteInto(rootPath)}
                  >
                    {t("explorer.paste")}
                    <ContextMenuShortcut>{PASTE_HINT}</ContextMenuShortcut>
                  </ContextMenuItem>
                  <ContextMenuSeparator />
                  <ContextMenuItem
                    className={COMPACT_ITEM}
                    onSelect={() => void copyPathToClipboard(rootPath)}
                  >
                    {t("explorer.copyPath")}
                  </ContextMenuItem>
                  <ContextMenuItem
                    className={COMPACT_ITEM}
                    onSelect={() => tree.refresh(rootPath)}
                  >
                    {t("explorer.refresh")}
                  </ContextMenuItem>
                </>
              )}
            </ContextMenuContent>
          </ContextMenu>
        ) : null}

        {dropConflict ? (
          <DropConflictDialog
            names={dropConflict.names}
            onChoose={answerConflict}
          />
        ) : null}

        {dnd.dragLabel ? (
          <div
            ref={dnd.ghostRef}
            className="pointer-events-none fixed left-0 top-0 z-50 flex items-center gap-1.5 rounded-sm border border-border/70 bg-card/95 px-2 py-1 text-[12px] text-foreground shadow-md"
          >
            {/* The mode is decided by the modifier at drop time, so it has to be
                visible before the drop or the user finds out too late. */}
            {dnd.copyMode ? (
              <span className="text-muted-foreground">+</span>
            ) : null}
            {dnd.copyMode
              ? t("explorer.dragCopy", { label: dnd.dragLabel })
              : dnd.dragLabel}
          </div>
        ) : null}
      </div>
    );
  }),
);

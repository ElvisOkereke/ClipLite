/** Library filters: views with counts, source apps, storage folders.
 *  Below 760 px it collapses to icons (labels stay as tooltips/aria labels). */
import type { ReactNode } from "react";
import type { FolderUsage } from "../../types";
import type { ClipFilter, Counts, LibraryViewKind } from "../../library";
import { formatBytes } from "../../format";

export type SidebarSelection = Omit<ClipFilter, "query">;

interface Props {
  counts: Counts;
  storage: FolderUsage[];
  selection: SidebarSelection;
  onSelect(s: SidebarSelection): void;
}

const ico = (d: ReactNode) => (
  <svg className="nav-ico" width="16" height="16" viewBox="0 0 24 24" fill="none" stroke="currentColor"
    strokeWidth="1.8" strokeLinecap="round" strokeLinejoin="round" aria-hidden>{d}</svg>
);
const ICONS: Record<LibraryViewKind, ReactNode> = {
  all: ico(<><rect x="3" y="3" width="7" height="7" rx="1.5" /><rect x="14" y="3" width="7" height="7" rx="1.5" /><rect x="3" y="14" width="7" height="7" rx="1.5" /><rect x="14" y="14" width="7" height="7" rx="1.5" /></>),
  replay: ico(<><path d="M3 12a9 9 0 1 0 3-6.7" /><path d="M3 4v5h5" /><path d="M12 8v4l3 2" /></>),
  recording: ico(<><circle cx="12" cy="12" r="9" /><circle cx="12" cy="12" r="3.5" fill="currentColor" /></>),
  favorites: ico(<path d="m12 3 2.7 5.6 6.1.9-4.4 4.3 1 6.1L12 17l-5.4 2.9 1-6.1-4.4-4.3 6.1-.9z" />),
};
const FOLDER_ICON = ico(<path d="M3 7a2 2 0 0 1 2-2h4l2 2h8a2 2 0 0 1 2 2v8a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2z" />);

const VIEWS: { view: LibraryViewKind; label: string }[] = [
  { view: "all", label: "All clips" },
  { view: "replay", label: "Replays" },
  { view: "recording", label: "Recordings" },
  { view: "favorites", label: "Favorites" },
];

function NavItem({ on, icon, label, sub, count, title, onClick }: {
  on: boolean; icon: ReactNode; label: string; sub?: string; count: string; title?: string; onClick(): void;
}) {
  return (
    <button type="button" className={`nav-item${on ? " on" : ""}`} aria-pressed={on}
      title={title ?? label} onClick={onClick}>
      {icon}
      <span className="nav-label">{label}{sub && <small>{sub}</small>}</span>
      <span className="nav-count">{count}</span>
    </button>
  );
}

/** Last folder name, e.g. `Y:\Clips\Replays` -> `Replays`; a drive root stays `Y:\`. */
const folderLabel = (f: string) => f.replace(/[\\/]+$/, "").split(/[\\/]/).pop() || f;

export function Sidebar({ counts, storage, selection: s, onSelect }: Props) {
  const plain = s.app === undefined && s.folder === undefined;
  const apps = Object.entries(counts.apps).sort((a, b) => b[1] - a[1] || a[0].localeCompare(b[0]));
  return (
    <aside className="nav" aria-label="Library filters">
      <h4>Library</h4>
      {VIEWS.map(v => (
        <NavItem key={v.view} on={plain && s.view === v.view} icon={ICONS[v.view]} label={v.label}
          count={String(counts[v.view])} onClick={() => onSelect({ view: v.view })} />
      ))}

      {apps.length > 0 && <h4>Sources</h4>}
      {apps.map(([app, n]) => (
        <NavItem key={app} on={s.app === app} label={app} count={String(n)}
          icon={<span className="nav-ico app-ico" aria-hidden>{app.slice(0, 1).toUpperCase()}</span>}
          onClick={() => onSelect({ view: "all", app })} />
      ))}

      {storage.length > 0 && <h4>Storage</h4>}
      {storage.map(f => (
        <NavItem key={f.folder} on={s.folder === f.folder} icon={FOLDER_ICON} label={folderLabel(f.folder)}
          count={formatBytes(f.clips_bytes)}
          sub={f.free_bytes !== null ? `${formatBytes(f.free_bytes)} free` : undefined}
          title={`${f.folder}\n${f.clip_count} clip${f.clip_count === 1 ? "" : "s"} · ${formatBytes(f.clips_bytes)}`
            + (f.free_bytes !== null ? ` · ${formatBytes(f.free_bytes)} free` : "")}
          onClick={() => onSelect({ view: "all", folder: f.folder })} />
      ))}
    </aside>
  );
}

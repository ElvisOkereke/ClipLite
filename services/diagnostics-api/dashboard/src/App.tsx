import { useEffect, useState, type ReactNode } from "react";
import { api } from "./api";
import { Link, match, useLocation } from "./router";
import type { Me } from "./types";
import Login from "./views/Login";
import Groups from "./views/Groups";
import GroupDetail from "./views/GroupDetail";
import ReportDetail from "./views/ReportDetail";
import Agent from "./views/Agent";

export default function App() {
  const { path, search } = useLocation();
  const route = match(path);
  if (route.name === "login") return <Login error={search.get("error")} />;
  return (
    <Shell>
      {route.name === "groups" && <Groups />}
      {route.name === "group" && <GroupDetail key={route.id} id={route.id} />}
      {route.name === "report" && <ReportDetail key={route.id} id={route.id} />}
      {route.name === "agent" && <Agent />}
      {route.name === "notFound" && (
        <div className="empty">
          Nothing here. <Link href="/">Back to groups</Link>
        </div>
      )}
    </Shell>
  );
}

function Shell({ children }: { children: ReactNode }) {
  const [me, setMe] = useState<Me | null>(null);
  useEffect(() => {
    api.me().then(setMe, () => undefined);
  }, []);
  const signOut = async () => {
    try {
      await api.logout();
    } finally {
      window.location.assign("/login");
    }
  };
  return (
    <div className="shell">
      <header className="topbar">
        <Link href="/" className="brand">
          <i /> ClipLite <span className="brand-sub">triage</span>
        </Link>
        <nav className="nav">
          <Link href="/">Groups</Link>
          <Link href="/agent">Agent</Link>
        </nav>
        <span className="spacer" />
        {me && <span className="who mono">@{me.login}</span>}
        <button className="btn btn-sm" onClick={signOut}>
          Sign out
        </button>
      </header>
      <main className="page">{children}</main>
    </div>
  );
}

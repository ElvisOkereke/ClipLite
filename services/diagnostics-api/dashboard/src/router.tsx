// A tiny History API router: the dashboard has a handful of routes, no library needed.
import { useEffect, useState, type AnchorHTMLAttributes, type MouseEvent } from "react";

const EVENT = "cliplite:navigate";

export function navigate(to: string) {
  window.history.pushState(null, "", to);
  window.dispatchEvent(new Event(EVENT));
  window.scrollTo(0, 0);
}

export function useLocation(): { path: string; search: URLSearchParams } {
  const read = () => ({ path: window.location.pathname, search: new URLSearchParams(window.location.search) });
  const [loc, setLoc] = useState(read);
  useEffect(() => {
    const on = () => setLoc(read());
    window.addEventListener("popstate", on);
    window.addEventListener(EVENT, on);
    return () => {
      window.removeEventListener("popstate", on);
      window.removeEventListener(EVENT, on);
    };
  }, []);
  return loc;
}

export type Route =
  | { name: "login" }
  | { name: "groups" }
  | { name: "group"; id: string }
  | { name: "report"; id: string }
  | { name: "agent" }
  | { name: "notFound" };

export function match(path: string): Route {
  if (path === "/login") return { name: "login" };
  if (path === "/" || path === "") return { name: "groups" };
  if (path === "/agent" || path === "/agent/") return { name: "agent" };
  let m = /^\/groups\/([^/]+)\/?$/.exec(path);
  if (m) return { name: "group", id: decodeURIComponent(m[1]) };
  m = /^\/reports\/([^/]+)\/?$/.exec(path);
  if (m) return { name: "report", id: decodeURIComponent(m[1]) };
  return { name: "notFound" };
}

/** An in-app link: plain clicks navigate without a reload; modified clicks open normally. */
export function Link({ href, onClick, ...rest }: AnchorHTMLAttributes<HTMLAnchorElement> & { href: string }) {
  const handle = (e: MouseEvent<HTMLAnchorElement>) => {
    onClick?.(e);
    if (e.defaultPrevented || e.button !== 0 || e.metaKey || e.ctrlKey || e.shiftKey || e.altKey) return;
    e.preventDefault();
    navigate(href);
  };
  return <a href={href} onClick={handle} {...rest} />;
}

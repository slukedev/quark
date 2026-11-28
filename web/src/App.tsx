import { Suspense, useEffect } from "react";
import { BrowserRouter, Navigate, Outlet, Route, Routes, useLocation } from "react-router";
import { SWRConfig } from "swr";
import { clearCache, swrConfig } from "./lib/data";
import { afterSignIn, canSee, homeFor } from "./lib/roles";
import { refresh, useSession } from "./lib/session";
import { pages, type PageId } from "./pages";
import { Shell } from "./shell/Shell";
import { Boot, PageFallback } from "./shell/Boot";
import { Toaster } from "./ui/toast";


function Lazy({ id }: { id: PageId }) {
  const { C } = pages[id];
  return (
    <Suspense fallback={<PageFallback />}>
      <C />
    </Suspense>
  );
}

function RequireSession() {
  const session = useSession();
  const location = useLocation();
  if (session.status === "loading") return <Boot />;
  if (session.status === "out") {
    const next = location.pathname + location.search;
    const params = new URLSearchParams();
    if (next !== "/" && session.reason !== "signed-out") params.set("next", next);
    if (session.reason === "expired") params.set("expired", "1");
    const q = params.toString();
    return <Navigate to={`/sign-in${q ? `?${q}` : ""}`} replace />;
  }
  if (!canSee(session.user.role, location.pathname)) return <Navigate to={homeFor(session.user.role)} replace />;
  return (
    <Shell user={session.user}>
      <Outlet />
    </Shell>
  );
}

function SignInRoute() {
  const session = useSession();
  if (session.status === "loading") return <Boot />;
  if (session.status === "in") {
    const next = new URLSearchParams(window.location.search).get("next");
    return <Navigate to={afterSignIn(session.user.role, next)} replace />;
  }
  return <Lazy id="signIn" />;
}

const basename = import.meta.env.BASE_URL.replace(/\/$/, "") || "/";

function AppRoutes() {
  return (
    <Routes>
      <Route path="/sign-in" element={<SignInRoute />} />
      <Route element={<RequireSession />}>
        <Route index element={<Lazy id="overview" />} />
        <Route path="people/*" element={<Lazy id="people" />} />
        <Route path="groups" element={<Lazy id="groups" />} />
        <Route path="settings" element={<Lazy id="settings" />} />
        <Route path="settings/update" element={<Lazy id="update" />} />
        <Route path="account" element={<Lazy id="account" />} />
        <Route path="*" element={<Navigate to="/" replace />} />
      </Route>
    </Routes>
  );
}

export function App() {
  const session = useSession();
  useEffect(() => {
    void refresh().catch(() => {});
  }, []);
  useEffect(() => {
    if (session.status === "out") void clearCache();
  }, [session.status]);
  return (
    <SWRConfig value={swrConfig}>
        <Toaster>
          <BrowserRouter basename={basename}>
            <AppRoutes />
          </BrowserRouter>
        </Toaster>
    </SWRConfig>
  );
}

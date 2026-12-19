import { lazy, Suspense } from "react";
import { BrowserRouter, Navigate, Routes, Route, useLocation } from "react-router-dom";
import { QueryClientProvider } from "@tanstack/react-query";
import { domAnimation, LazyMotion } from "motion/react";
import { ThemeProvider } from "./context/ThemeContext";
import { I18nProvider } from "./i18n/I18nContext";
import { AuthProvider, useAuth } from "./context/AuthContext";
import { WorkspaceProvider } from "./context/WorkspaceContext";
import { ToastProvider } from "./components/ui/Toast";
import { ProjectSpinner } from "./components/ui/ProjectSpinner";
import { ErrorBoundary } from "./components/ErrorBoundary";

import { createQueryClient } from "./lib/queryClient";

// Pages
import { LandingPage } from "./pages/LandingPage";

const LoginPage = lazy(() => import("./pages/LoginPage").then(m => ({ default: m.LoginPage })));
const RegisterPage = lazy(() => import("./pages/RegisterPage").then(m => ({ default: m.RegisterPage })));
const ForgotPasswordPage = lazy(() => import("./pages/ForgotPasswordPage").then(m => ({ default: m.ForgotPasswordPage })));
const ResetPasswordPage = lazy(() => import("./pages/ResetPasswordPage").then(m => ({ default: m.ResetPasswordPage })));
const IntakeFormPage = lazy(() => import("./pages/IntakeFormPage").then(m => ({ default: m.IntakeFormPage })));
const SharedDocPage = lazy(() => import("./pages/SharedDocPage").then(m => ({ default: m.SharedDocPage })));
const PublicRoadmapPage = lazy(() => import("./pages/PublicRoadmapPage").then(m => ({ default: m.PublicRoadmapPage })));
const OAuthAuthorizePage = lazy(() => import("./pages/OAuthAuthorizePage").then(m => ({ default: m.OAuthAuthorizePage })));
const ProtectedLayout = lazy(() => import("./ProtectedLayout"));

const queryClient = createQueryClient();

function HomeRoute() {
  const { user } = useAuth();
  return user ? <Navigate to="/dashboard" replace /> : <LandingPage />;
}

export function App() {
  return (
    <QueryClientProvider client={queryClient}>
      <LazyMotion features={domAnimation} strict>
        <I18nProvider>
          <ThemeProvider defaultTheme="system">
            <ToastProvider>
              <AuthProvider>
                <WorkspaceProvider>
                  <BrowserRouter>
                    <AppRoutes />
                  </BrowserRouter>
                </WorkspaceProvider>
              </AuthProvider>
            </ToastProvider>
          </ThemeProvider>
        </I18nProvider>
      </LazyMotion>
    </QueryClientProvider>
  );
}

function AppRoutes() {
  const location = useLocation();
  return (
    <ErrorBoundary resetKey={location.pathname}>
      <Routes>
        <Route path="/" element={<HomeRoute />} />
        <Route path="/login" element={<Suspense fallback={<ProjectSpinner fullScreen message="Loading…" />}><LoginPage /></Suspense>} />
        <Route path="/register" element={<Suspense fallback={<ProjectSpinner fullScreen message="Loading…" />}><RegisterPage /></Suspense>} />
        <Route path="/forgot-password" element={<Suspense fallback={<ProjectSpinner fullScreen message="Loading…" />}><ForgotPasswordPage /></Suspense>} />
        <Route path="/reset-password" element={<Suspense fallback={<ProjectSpinner fullScreen message="Loading…" />}><ResetPasswordPage /></Suspense>} />
        <Route path="/forms/:slug" element={<Suspense fallback={<ProjectSpinner fullScreen message="Loading form…" />}><IntakeFormPage /></Suspense>} />
        <Route path="/shared/docs/:token" element={<Suspense fallback={<ProjectSpinner fullScreen message="Loading shared document…" />}><SharedDocPage /></Suspense>} />
        <Route path="/roadmap/:slug" element={<Suspense fallback={<ProjectSpinner fullScreen message="Loading roadmap…" />}><PublicRoadmapPage /></Suspense>} />
        <Route path="/oauth/authorize" element={<Suspense fallback={<ProjectSpinner fullScreen message="Loading authorization…" />}><OAuthAuthorizePage /></Suspense>} />
        <Route path="/*" element={<Suspense fallback={<ProjectSpinner fullScreen message="Loading Kanbrix…" />}><ProtectedLayout /></Suspense>} />
      </Routes>
    </ErrorBoundary>
  );
}

export default App;

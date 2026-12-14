import { AlertTriangle } from "lucide-react";
import { Component, type ErrorInfo, Fragment, type ReactNode } from "react";
import { useTranslation } from "react-i18next";
import { Button } from "@/components/ui/button";
import { useErrorText } from "@/ipc/client";
import { useTabs } from "./tabsStore";

/**
 * Logs a render error caught by a boundary: the error's name and message
 * and the component stack only. Never the error object itself, props or
 * state, which may hold connection settings or values.
 */
export function logRenderError(where: string, error: unknown, componentStack: string | null | undefined) {
  const what = error instanceof Error ? `${error.name}: ${error.message}` : typeof error;
  console.error(`[navichicken] render error in ${where}: ${what}${componentStack ?? ""}`);
}

interface BoundaryProps {
  /** Where it sits, for the log ("app", "tab"). */
  where: string;
  /** What is shown instead of `children` after an error; `reset` shows them again, freshly mounted. */
  fallback: (error: unknown, reset: () => void) => ReactNode;
  children: ReactNode;
}

interface BoundaryState {
  error: { value: unknown } | null;
  /** Bumped by `reset`: the children are mounted again from scratch. */
  generation: number;
}

/**
 * Keeps a render error inside the part of the window it happened in: that
 * part shows `fallback` and the rest of the app keeps working. Without it,
 * React unmounts the whole tree and the window turns blank.
 */
export class ErrorBoundary extends Component<BoundaryProps, BoundaryState> {
  state: BoundaryState = { error: null, generation: 0 };

  static getDerivedStateFromError(error: unknown): Partial<BoundaryState> {
    return { error: { value: error } };
  }

  componentDidCatch(error: unknown, info: ErrorInfo) {
    logRenderError(this.props.where, error, info.componentStack);
  }

  private reset = () => this.setState((s) => ({ error: null, generation: s.generation + 1 }));

  render() {
    if (this.state.error) return this.props.fallback(this.state.error.value, this.reset);
    return <Fragment key={this.state.generation}>{this.props.children}</Fragment>;
  }
}

/** What a tab shows when its content failed to render: the error, "Reload view" and "Close tab". */
function TabErrorView({ error, tabId, onReload }: { error: unknown; tabId: string; onReload: () => void }) {
  const { t } = useTranslation();
  const errorText = useErrorText();
  return (
    <div role="alert" className="flex h-full flex-col items-center justify-center gap-3 p-6 text-center">
      <AlertTriangle className="size-6 text-destructive" aria-hidden />
      <p className="font-medium">{t("crash.tab_title")}</p>
      <p className="max-w-xl text-sm break-words text-muted-foreground">{errorText(error)}</p>
      <div className="flex gap-2">
        <Button type="button" size="sm" onClick={onReload}>
          {t("crash.reload_view")}
        </Button>
        <Button type="button" size="sm" variant="outline" onClick={() => useTabs.getState().close(tabId)}>
          {t("crash.close_tab")}
        </Button>
      </div>
    </div>
  );
}

/** One tab's content: an error in it is shown in that tab only. */
export function TabErrorBoundary({ tabId, children }: { tabId: string; children: ReactNode }) {
  return (
    <ErrorBoundary where="tab" fallback={(error, reset) => <TabErrorView error={error} tabId={tabId} onReload={reset} />}>
      {children}
    </ErrorBoundary>
  );
}

/** What the window shows when the app shell failed to render: the error and "Reload app view". */
function AppErrorView({ error, onReload }: { error: unknown; onReload: () => void }) {
  const { t } = useTranslation();
  const errorText = useErrorText();
  return (
    <div role="alert" className="flex h-full flex-col items-center justify-center gap-3 p-6 text-center">
      <AlertTriangle className="size-8 text-destructive" aria-hidden />
      <p className="text-lg font-medium">{t("crash.app_title")}</p>
      <p className="max-w-xl text-sm break-words text-muted-foreground">{errorText(error)}</p>
      <Button type="button" onClick={onReload}>
        {t("crash.reload_app")}
      </Button>
    </div>
  );
}

/** The whole app view: an error anywhere outside a tab shows a recoverable view instead of a blank window. */
export function AppErrorBoundary({ children }: { children: ReactNode }) {
  return (
    <ErrorBoundary where="app" fallback={(error, reset) => <AppErrorView error={error} onReload={reset} />}>
      {children}
    </ErrorBoundary>
  );
}

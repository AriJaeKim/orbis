import { Component, useEffect, useRef, type ReactNode } from "react";
import { retryFailedPanels } from "../lazyPanels";
import { focusModalOnOpen, handleModalKeyDown } from "../modalFocus";

type Props = {
  /// Panel name shown in the fallback.
  name: string;
  children: ReactNode;
  /// For overlays: closes the owner so a failed modal does not leave the shell inert.
  onDismiss?: () => void;
  modal?: boolean;
};

function ModalFailure({ name, children, onDismiss }: Props & { onDismiss: () => void }) {
  const dialog = useRef<HTMLDivElement>(null);
  // eslint-disable-next-line no-restricted-syntax -- Focus Retry after the shell saves the opener and becomes inert.
  useEffect(() => {
    focusModalOnOpen(dialog.current);
    const keyDown = (event: KeyboardEvent) => {
      const handled = handleModalKeyDown(event, dialog.current, document.activeElement, onDismiss);
      // Keep shortcuts from opening another overlay above the recovery actions.
      if (handled !== "none" || event.ctrlKey || event.metaKey) event.stopPropagation();
    };
    document.addEventListener("keydown", keyDown);
    return () => document.removeEventListener("keydown", keyDown);
  }, [onDismiss]);
  return (
    <div className="onboarding-backdrop" role="dialog" aria-modal="true" aria-label={name} ref={dialog}>
      {children}
    </div>
  );
}

/// One failed panel (render error or chunk load) shows a retry card; the rest of the shell keeps running.
export class PanelErrorBoundary extends Component<Props, { failed: boolean }> {
  state = { failed: false };

  static getDerivedStateFromError() {
    return { failed: true };
  }

  private retry = () => {
    retryFailedPanels();
    this.setState({ failed: false });
  };

  private dismiss = () => {
    // Allow the next open to load a fresh chunk without rendering the failed child again now.
    retryFailedPanels();
    this.props.onDismiss?.();
  };

  render() {
    if (!this.state.failed) return this.props.children;
    const { name, onDismiss, modal } = this.props;
    const banner = (
      <div className="banner error" role="alert">
        <strong>{name} stopped working.</strong> The rest of the app is still running.{" "}
        <button type="button" className="btn" onClick={this.retry}>Retry {name}</button>
        {onDismiss && <button type="button" className="btn" onClick={this.dismiss}>Close {name}</button>}
      </div>
    );
    return modal && onDismiss
      ? <ModalFailure name={name} onDismiss={this.dismiss}>{banner}</ModalFailure>
      : banner;
  }
}

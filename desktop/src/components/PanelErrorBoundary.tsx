import { Component, type ReactNode } from "react";
import { retryFailedPanels } from "../lazyPanels";

type Props = {
  /// Panel name shown in the fallback.
  name: string;
  children: ReactNode;
  /// For overlays: closes the owner so a failed modal does not leave the shell inert.
  onDismiss?: () => void;
};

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
    this.props.onDismiss?.();
    this.retry();
  };

  render() {
    if (!this.state.failed) return this.props.children;
    const { name, onDismiss } = this.props;
    return (
      <div className="banner error" role="alert">
        <strong>{name} stopped working.</strong> The rest of the app is still running.{" "}
        <button type="button" className="btn" onClick={this.retry}>Retry {name}</button>
        {onDismiss && <button type="button" className="btn" onClick={this.dismiss}>Close {name}</button>}
      </div>
    );
  }
}

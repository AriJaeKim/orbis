import { useEffect, useId, useMemo, useRef, useState } from "react";

import "./tailscaleQr.css";
import {
  DEFAULT_PHONE_SETUP_TIPS,
  encodeQrMatrix,
  qrMatrixToSvgPath,
  validateTailscalePairingUrl,
  type PhoneSetupTip,
} from "./tailscaleQrModel";

export type CopyStatus = "idle" | "copied" | "failed";

export interface TailscaleQrCardProps {
  /** HTTPS Tailscale MagicDNS pairing URL. */
  pairingUrl?: string;
  /** Optional card heading override. */
  title?: string;
  /** Optional subtitle override. */
  subtitle?: string;
  /** Optional device label displayed alongside MagicDNS metadata. */
  deviceLabel?: string;
  /** Allow inline editing of the MagicDNS URL inside the card. */
  editable?: boolean;
  /** Fired when the user edits the URL in editable mode. */
  onPairingUrlChange?: (nextUrl: string) => void;
  /** Optional clipboard handler override (defaults to navigator.clipboard.writeText). */
  onCopyUrl?: (url: string) => Promise<void> | void;
  /** Optional custom phone setup tips list. */
  tips?: readonly PhoneSetupTip[];
  /** Milliseconds to hold the "Copied!" state before resetting. Defaults to 2500ms. */
  copyFeedbackMs?: number;
  /** Optional extra CSS class name. */
  className?: string;
}

const DEFAULT_COPY_FEEDBACK_MS = 2500;

export function TailscaleQrCard(props: TailscaleQrCardProps) {
  const {
    pairingUrl = "",
    title = "Tailscale Phone Pairing",
    subtitle = "Scan from your phone over your private MagicDNS tailnet or copy the HTTPS pairing URL.",
    deviceLabel,
    editable = false,
    onPairingUrlChange,
    onCopyUrl,
    tips = DEFAULT_PHONE_SETUP_TIPS,
    copyFeedbackMs = DEFAULT_COPY_FEEDBACK_MS,
    className,
  } = props;

  const [internalUrl, setInternalUrl] = useState(pairingUrl);
  const [copyStatus, setCopyStatus] = useState<CopyStatus>("idle");
  const resetTimerRef = useRef<ReturnType<typeof setTimeout> | null>(null);

  const headingId = useId();
  const inputId = useId();
  const errorId = useId();
  const qrTitleId = useId();
  const tipsHeadingId = useId();

  // Keep uncontrolled editable state synced when the parent updates pairingUrl.
  const [syncedPairingUrl, setSyncedPairingUrl] = useState(pairingUrl);
  if (syncedPairingUrl !== pairingUrl) {
    setSyncedPairingUrl(pairingUrl);
    setInternalUrl(pairingUrl);
  }

  const effectiveUrl = editable && !onPairingUrlChange ? internalUrl : pairingUrl;

  const validation = useMemo(() => validateTailscalePairingUrl(effectiveUrl), [effectiveUrl]);

  const qrRender = useMemo(() => {
    if (!validation.valid) return null;
    const matrix = encodeQrMatrix(validation.parsed.normalizedUrl);
    const totalSize = matrix.size + matrix.quietZone * 2;
    const pathD = qrMatrixToSvgPath(matrix);
    return { matrix, totalSize, pathD };
  }, [validation]);

  // Copy feedback belongs to the URL that was copied.
  const [feedbackUrl, setFeedbackUrl] = useState(effectiveUrl);
  if (feedbackUrl !== effectiveUrl) {
    setFeedbackUrl(effectiveUrl);
    setCopyStatus("idle");
  }

  // eslint-disable-next-line no-restricted-syntax -- cancel the copy-feedback timer when the URL changes and on unmount.
  useEffect(() => {
    return () => {
      if (resetTimerRef.current !== null) {
        clearTimeout(resetTimerRef.current);
        resetTimerRef.current = null;
      }
    };
  }, [effectiveUrl]);

  const scheduleCopyReset = () => {
    if (resetTimerRef.current !== null) {
      clearTimeout(resetTimerRef.current);
    }
    resetTimerRef.current = setTimeout(() => {
      setCopyStatus("idle");
      resetTimerRef.current = null;
    }, copyFeedbackMs);
  };

  const handleCopy = async () => {
    if (!validation.valid) return;
    const targetUrl = validation.parsed.normalizedUrl;
    try {
      if (onCopyUrl) {
        await onCopyUrl(targetUrl);
      } else if (typeof navigator !== "undefined" && navigator.clipboard?.writeText) {
        await navigator.clipboard.writeText(targetUrl);
      } else {
        throw new Error("Clipboard API unavailable");
      }
      setCopyStatus("copied");
      scheduleCopyReset();
    } catch {
      setCopyStatus("failed");
      scheduleCopyReset();
    }
  };

  const handleInputChange = (nextValue: string) => {
    if (!onPairingUrlChange) {
      setInternalUrl(nextValue);
    }
    onPairingUrlChange?.(nextValue);
  };

  const statusPillClass = validation.valid
    ? "tsqr-pill tsqr-pill-ok"
    : validation.errorCode === "empty"
      ? "tsqr-pill tsqr-pill-muted"
      : "tsqr-pill tsqr-pill-err";

  const statusPillLabel = validation.valid
    ? "HTTPS MagicDNS Ready"
    : validation.errorCode === "empty"
      ? "Awaiting MagicDNS URL"
      : "Invalid Pairing URL";

  const copyButtonLabel =
    copyStatus === "copied" ? "Copied!" : copyStatus === "failed" ? "Copy Failed" : "Copy URL";

  const liveAnnouncement =
    copyStatus === "copied"
      ? "Pairing URL copied to clipboard."
      : copyStatus === "failed"
        ? "Could not copy automatically. Select and copy the URL manually."
        : "";

  return (
    <section
      className={className ? `tsqr-card ${className}` : "tsqr-card"}
      aria-labelledby={headingId}
      data-testid="tailscale-qr-card"
    >
      <header className="tsqr-header">
        <div className="tsqr-title-block">
          <h2 id={headingId} className="tsqr-title">
            {title}
          </h2>
          <p className="tsqr-subtitle">{subtitle}</p>
        </div>
        <div className="tsqr-badges">
          <span className={statusPillClass} data-testid="tailscale-qr-status-pill">
            {statusPillLabel}
          </span>
          {validation.valid && (
            <span className="tsqr-pill" data-testid="tailscale-qr-tailnet-pill">
              {validation.parsed.tailnetName}.ts.net
            </span>
          )}
        </div>
      </header>

      <div className="tsqr-body">
        <div className="tsqr-qr-col">
          {validation.valid && qrRender ? (
            <>
              <div className="tsqr-qr-frame" data-testid="tailscale-qr-frame">
                <svg
                  className="tsqr-qr-svg"
                  role="img"
                  aria-labelledby={qrTitleId}
                  viewBox={`0 0 ${qrRender.totalSize} ${qrRender.totalSize}`}
                  data-testid="tailscale-qr-svg"
                  data-qr-version={qrRender.matrix.version}
                  data-qr-size={qrRender.matrix.size}
                >
                  <title id={qrTitleId}>
                    {`Tailscale MagicDNS pairing QR code for ${validation.parsed.hostname}`}
                  </title>
                  <rect
                    x={0}
                    y={0}
                    width={qrRender.totalSize}
                    height={qrRender.totalSize}
                    fill="#ffffff"
                  />
                  <path d={qrRender.pathD} fill="#0b0f17" />
                </svg>
              </div>
              <p className="tsqr-qr-caption" data-testid="tailscale-qr-caption">
                {`QR v${qrRender.matrix.version} · EC-${qrRender.matrix.ecLevel} · ${qrRender.matrix.size}×${qrRender.matrix.size}`}
              </p>
            </>
          ) : (
            <div
              className="tsqr-qr-frame is-invalid"
              data-testid="tailscale-qr-placeholder"
              aria-hidden="true"
            >
              <p className="tsqr-placeholder-msg">
                QR matrix disabled until a valid HTTPS MagicDNS URL is provided.
              </p>
            </div>
          )}
        </div>

        <div className="tsqr-details-col">
          {editable && (
            <div className="tsqr-field">
              <label htmlFor={inputId} className="tsqr-label">
                MagicDNS HTTPS Pairing URL
              </label>
              <input
                id={inputId}
                type="url"
                className={validation.valid ? "tsqr-input" : "tsqr-input is-invalid"}
                value={effectiveUrl}
                onChange={(e) => handleInputChange(e.target.value)}
                placeholder="Paste Tailscale MagicDNS pairing URL"
                autoComplete="off"
                spellCheck={false}
                aria-invalid={!validation.valid}
                aria-describedby={!validation.valid ? errorId : undefined}
                data-testid="tailscale-qr-input"
              />
            </div>
          )}

          {validation.valid ? (
            <>
              <div className="tsqr-field">
                <span className="tsqr-label">Verified MagicDNS Pairing URL</span>
                <div className="tsqr-url-box">
                  <code className="tsqr-url-code" data-testid="tailscale-qr-url">
                    {validation.parsed.normalizedUrl}
                  </code>
                  <button
                    type="button"
                    className="tsqr-btn tsqr-btn-primary"
                    onClick={() => void handleCopy()}
                    data-testid="tailscale-qr-copy-btn"
                  >
                    {copyButtonLabel}
                  </button>
                </div>
                <p
                  className={
                    copyStatus === "failed" ? "tsqr-live-status is-error" : "tsqr-live-status"
                  }
                  role="status"
                  aria-live="polite"
                  data-testid="tailscale-qr-copy-status"
                >
                  {liveAnnouncement}
                </p>
              </div>

              <dl className="tsqr-meta" data-testid="tailscale-qr-meta">
                <div className="tsqr-meta-item">
                  <dt>Machine</dt>
                  <dd>{deviceLabel || validation.parsed.machineName}</dd>
                </div>
                <div className="tsqr-meta-item">
                  <dt>MagicDNS Host</dt>
                  <dd>{validation.parsed.hostname}</dd>
                </div>
                <div className="tsqr-meta-item">
                  <dt>Transport</dt>
                  <dd>{validation.parsed.port ? `HTTPS :${validation.parsed.port}` : "HTTPS :443"}</dd>
                </div>
              </dl>
            </>
          ) : (
            <>
              <p
                id={errorId}
                className="tsqr-alert"
                role="alert"
                data-testid="tailscale-qr-error"
              >
                {validation.error}
              </p>
              <div className="tsqr-url-box">
                <span className="tsqr-placeholder-msg">
                  Copy disabled until the pairing URL passes HTTPS MagicDNS validation.
                </span>
                <button
                  type="button"
                  className="tsqr-btn"
                  disabled
                  data-testid="tailscale-qr-copy-btn"
                >
                  Copy URL
                </button>
              </div>
            </>
          )}
        </div>
      </div>

      {tips.length > 0 && (
        <section
          className="tsqr-tips"
          aria-labelledby={tipsHeadingId}
          data-testid="tailscale-qr-tips"
        >
          <h3 id={tipsHeadingId} className="tsqr-tips-heading">
            Phone Setup Tips
          </h3>
          <ol className="tsqr-tips-list">
            {tips.map((tip) => (
              <li key={tip.id} className="tsqr-tip-item">
                <span className="tsqr-tip-title">{tip.title}: </span>
                <span>{tip.detail}</span>
              </li>
            ))}
          </ol>
        </section>
      )}
    </section>
  );
}

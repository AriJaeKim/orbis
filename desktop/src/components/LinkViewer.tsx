import { mediaKindOf } from "../daemonMedia";
import type { LinkRequest } from "../linkTargets";
import { WorkPanel } from "../routeRegistry";
import { FileArtifactCard } from "./ArtifactCard";
import { HtmlPreviewCard } from "./HtmlPreviewCard";
import { MediaModal } from "./MediaLightbox";
import { fileName, MediaPlayers, SvgFileLightbox } from "./MediaPlayers";
import { T3ThreadTranscript } from "./T3ThreadTranscript";
import { GalleryLightbox } from "./TranscriptImages";

type Props = { target: Exclude<LinkRequest, { kind: "pull_request" }>; onClose: () => void };

/** One followed link, over the app. Every read goes through the allowlisted daemon endpoints. */
export function LinkViewer({ target, onClose }: Props) {
  if (target.kind === "failed") {
    return (
      <MediaModal label="Link" onClose={onClose}>
        <p role="alert">The browser did not open. Copy the address instead:</p>
        <p className="fw-artifact-path"><code>{target.url}</code></p>
      </MediaModal>
    );
  }
  if (target.kind === "thread") {
    return <MediaModal label="T3 thread" onClose={onClose}><T3ThreadTranscript threadId={target.id} /></MediaModal>;
  }
  if (target.kind === "backlog") {
    return <MediaModal label={target.id + " · Queue & bookmarks"} onClose={onClose}><WorkPanel id="queue-bookmarks" itemId={target.id} /></MediaModal>;
  }
  const { path, line, endLine } = target;
  const kind = line ? "code" : mediaKindOf(path) ?? "code";
  if (kind === "image") return <GalleryLightbox source={{ kind: "local", value: path }} onClose={onClose} />;
  if (kind === "svg") return <SvgFileLightbox path={path} onClose={onClose} />;
  return (
    <MediaModal label={fileName(path)} onClose={onClose}>
      {kind === "video" || kind === "audio" ? <MediaPlayers items={[{ kind, path }]} />
        : kind === "html" ? <HtmlPreviewCard title={fileName(path)} path={path} />
          : <FileArtifactCard reference={{ kind, path, line, endLine }} open />}
    </MediaModal>
  );
}

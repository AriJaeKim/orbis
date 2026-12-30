import { uploadDaemonAttachment } from "./daemonThreads";

export const MAX_COMPOSER_FILES = 8;
export const MAX_COMPOSER_FILE_BYTES = 12 * 1024 * 1024;
export const ATTACHMENT_ONLY_PROMPT = "Review the attached files.";

// Keep in sync with web_host_routes/attachments.rs ATTACHMENT_MIME_ALLOWLIST.
const mimeByExtension: Record<string, string> = {
  png: "image/png", jpeg: "image/jpeg", jpg: "image/jpeg", webp: "image/webp", gif: "image/gif",
  mp4: "video/mp4", webm: "video/webm", mov: "video/quicktime", pdf: "application/pdf",
  txt: "text/plain", md: "text/markdown", json: "application/json", csv: "text/csv", zip: "application/zip",
  mp3: "audio/mpeg", wav: "audio/wav", ogg: "audio/ogg", m4a: "audio/mp4", svg: "image/svg+xml",
};
// Browsers report these alternate names for the same files.
const aliases = ["image/jpg", "audio/mp3", "audio/x-wav", "audio/m4a", "audio/x-m4a"];
const supported = new Set([...Object.values(mimeByExtension), ...aliases]);
export const COMPOSER_FILE_ACCEPT = [...supported, ...Object.keys(mimeByExtension).map(ext => "." + ext)].join(",");

export function composerFileType(file: File): string {
  const type = file.type.toLowerCase().split(";")[0].trim();
  if (type && type !== "application/octet-stream") return type;
  const ext = /\.([a-z0-9]+)$/i.exec(file.name)?.[1].toLowerCase();
  return ext ? mimeByExtension[ext] ?? "" : "";
}

export function validateComposerFiles(files: readonly File[]): void {
  if (files.length > MAX_COMPOSER_FILES) throw new Error("Attach up to 8 files.");
  for (const file of files) {
    if (!Number.isSafeInteger(file.size) || file.size <= 0 || file.size > MAX_COMPOSER_FILE_BYTES) {
      throw new Error(`Choose a nonempty file up to 12 MiB. Check ${file.name}.`);
    }
    if (!supported.has(composerFileType(file))) throw new Error(`Unsupported attachment type for ${file.name}.`);
  }
}

function readFile(file: File): Promise<string> {
  return new Promise((resolve, reject) => {
    const reader = new FileReader();
    const fail = () => reject(new Error(`Could not read ${file.name}.`));
    reader.onabort = reader.onerror = fail;
    reader.onload = () => typeof reader.result === "string" ? resolve(reader.result) : fail();
    const type = composerFileType(file);
    reader.readAsDataURL(file.type === type ? file : file.slice(0, file.size, type));
  });
}

type Upload = { upload_id: string };
const receipts = new WeakMap<File, Promise<Upload>>();
const reads = new WeakMap<File, Promise<string>>();

// The desktop webview allows data: images but not blob: URLs. Reuse a
// simultaneous preview read without pinning the encoded bytes after it settles.
export function readComposerFile(file: File): Promise<string> {
  let task = reads.get(file);
  if (!task) {
    task = limitRead(() => readFile(file)).finally(() => reads.delete(file));
    reads.set(file, task);
  }
  return task;
}

function concurrencyLimit(max: number) {
  const waiting: Array<() => void> = [];
  let active = 0;
  return async function run<T>(work: () => Promise<T>): Promise<T> {
    if (active >= max) await new Promise<void>(resume => waiting.push(resume));
    else active++;
    try {
      return await work();
    } finally {
      const next = waiting.shift();
      if (next) next();
      else active--;
    }
  };
}

// Limit previews as well as uploads. An upload holds its slot while reading
// so the upload queue never accumulates encoded copies of the remaining files.
const limitRead = concurrencyLimit(2);
const limitUpload = concurrencyLimit(2);

function receipt(file: File): Promise<Upload> {
  let task = receipts.get(file);
  if (!task) {
    task = limitUpload(async () => {
      const { upload_id } = await uploadDaemonAttachment(await readComposerFile(file), file.name);
      return { upload_id };
    }).catch(error => {
      receipts.delete(file);
      throw error;
    });
    receipts.set(file, task);
  }
  return task;
}

export async function uploadComposerFiles(files: readonly File[]): Promise<Upload[]> {
  validateComposerFiles(files);
  return Promise.all(files.map(receipt));
}

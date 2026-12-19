// @vitest-environment jsdom
import { beforeEach, expect, it, vi } from "vitest";
import { MAX_COMPOSER_FILE_BYTES, uploadComposerFiles, validateComposerFiles } from "./composerUploads";
import { uploadDaemonAttachment } from "./daemonThreads";

vi.mock("./daemonThreads", () => ({ uploadDaemonAttachment: vi.fn() }));
const upload = vi.mocked(uploadDaemonAttachment);
const png = (name = "test.png") => new File(["a"], name, { type: "image/png" });
const saved = (name = "test.png") => ({ upload_id: "att-" + name, name, mime: "image/png", bytes: 1 });

beforeEach(() => {
  upload.mockReset().mockImplementation(async (_, name) => saved(name));
});

it("validates the entire batch before reading or uploading and allows the exact caps", async () => {
  const eight = Array.from({ length: 8 }, (_, i) => png(i + ".png"));
  const atLimit = Object.defineProperty(png(), "size", { value: MAX_COMPOSER_FILE_BYTES });
  const tooBig = Object.defineProperty(png(), "size", { value: MAX_COMPOSER_FILE_BYTES + 1 });
  validateComposerFiles([atLimit, ...eight.slice(1)]);
  await expect(uploadComposerFiles([...eight, png()])).rejects.toThrow("8 files");
  await expect(uploadComposerFiles([png(), tooBig])).rejects.toThrow("12 MiB");
  await expect(uploadComposerFiles([new File([], "empty.jpg")])).rejects.toThrow("nonempty");
  await expect(uploadComposerFiles([new File(["a"], "bad.png", { type: "image/svg+xml" })])).rejects.toThrow("Unsupported");
  await expect(uploadComposerFiles([new File(["a"], "unknown.bin")])).rejects.toThrow("Unsupported");
  expect(upload).not.toHaveBeenCalled();
});

it("normalizes missing MIME types and sends only the receipt ID to the prompt", async () => {
  expect(await uploadComposerFiles([new File(["a"], "README.MD")])).toEqual([{ upload_id: "att-README.MD" }]);
  expect(upload).toHaveBeenCalledWith("data:text/markdown;base64,YQ==", "README.MD");
});

it("shares pending uploads across composers, bounds concurrency and preserves selection order", async () => {
  const files = Array.from({ length: 6 }, (_, i) => png(i + ".png"));
  let active = 0, peak = 0;
  upload.mockImplementation(async (_, name) => {
    peak = Math.max(peak, ++active);
    await new Promise(resolve => setTimeout(resolve, name === "0.png" ? 20 : 5));
    active--;
    return saved(name);
  });
  const [first, second] = await Promise.all([uploadComposerFiles(files.slice(0, 4)), uploadComposerFiles(files.slice(2))]);
  expect(peak).toBe(2);
  expect(upload).toHaveBeenCalledTimes(6);
  const expected = files.map(file => ({ upload_id: "att-" + file.name }));
  expect(first).toEqual(expected.slice(0, 4));
  expect(second).toEqual(expected.slice(2));
});

it("retries only failed uploads and does not alias distinct files with identical names", async () => {
  const files = [png("ok.png"), png("retry.png")];
  let failed = false;
  upload.mockImplementation(async (_, name) => {
    if (!failed && name === "retry.png") {
      failed = true;
      throw new Error("offline");
    }
    return saved(name);
  });
  await expect(uploadComposerFiles(files)).rejects.toThrow("offline");
  await uploadComposerFiles(files);
  await uploadComposerFiles([files[0], png("ok.png")]);
  expect(upload.mock.calls.filter(([, name]) => name === "ok.png")).toHaveLength(2);
  expect(upload.mock.calls.filter(([, name]) => name === "retry.png")).toHaveLength(2);
});

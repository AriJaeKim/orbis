/* Text for the GPU line of the hardware card. */
(function (host) {
  "use strict";
  const GIB = 1024 ** 3;
  const size = bytes => (bytes / GIB).toFixed(1) + " GB";
  function adapter(gpu) {
    const memory = gpu.dedicated_bytes == null || gpu.shared_bytes == null
      ? "memory unknown"
      : size(gpu.dedicated_bytes) + " dedicated, " + size(gpu.shared_bytes) + " shared";
    return (gpu.name || "Unnamed GPU") + (gpu.software ? " (software)" : "") + " · " + memory;
  }
  host.fwGpuMemoryText = report => {
    const adapters = Array.isArray(report?.adapters) ? report.adapters : [];
    if (report?.state === "ready" && adapters.length) return adapters.map(adapter).join("; ");
    const reason = report?.reason || (report?.state === "ready" ? "no graphics adapter found" : "not reported");
    return "Unknown (" + reason + ")";
  };
})(window);

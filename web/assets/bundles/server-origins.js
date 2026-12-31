
function serverOrigin(raw, legacy = false) {
  const invalid = "Use an HTTPS origin or local HTTP (localhost or 127.0.0.1), without credentials, path, query or fragment.";
  if (typeof raw !== "string" || raw.length > 2048 || !/^https?:\/\/[^\s\\/?#@]+\/?$/i.test(raw)) throw Error(invalid);
  let url;
  try { url = new URL(raw); } catch { throw Error(invalid); }
  if (url.origin.length > 2048 || (!legacy && url.protocol === "http:" &&
      !["localhost", "127.0.0.1"].includes(url.hostname))) throw Error(invalid);
  return url.origin;
}

function openServerOrigin(raw) {
  const origin = serverOrigin(raw);
  const phone = window.FleetWatchPhone;
  if (phone && typeof phone.setServerUrl !== "function") {
    throw Error("Update the app or switch using Server URL in Phone settings.");
  }
  if (phone && !phone.setServerUrl(origin)) throw Error("The app could not save this server. Use an HTTPS origin.");
  window.location.assign(origin);
}

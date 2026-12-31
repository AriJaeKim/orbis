export interface Connection {
  serverUrl: string;
  token: string;
  allowPrivateHttp: boolean;
}

const MIN_TOKEN_LENGTH = 32;
const MAX_TOKEN_LENGTH = 256;

// Require a bare origin and inspect the literal host before URL canonicalization.
const ORIGIN = /^(https?):\/\/([a-z0-9.-]+|\[[a-f0-9:.]+\])(?::([0-9]+))?\/*$/i;
const IPV4 = /^(0|[1-9][0-9]{0,2})\.(0|[1-9][0-9]{0,2})\.(0|[1-9][0-9]{0,2})\.(0|[1-9][0-9]{0,2})$/;
const DNS_LABEL = /^[a-z0-9](?:[a-z0-9-]{0,61}[a-z0-9])?$/;

function isPrivateIp(host: string): boolean {
  if (!IPV4.test(host)) return false;
  const octets = host.split('.').map(Number);
  if (octets.some(octet => octet > 255)) return false;
  const [first, second] = octets;
  return first === 10 || (first === 172 && second >= 16 && second <= 31)
    || (first === 192 && second === 168) || (first === 100 && second >= 64 && second <= 127);
}

export function validateServerUrl(input: string, allowPrivateHttp = false): string {
  const candidate = input.trim();
  const authority = ORIGIN.exec(candidate);
  if (!authority) throw new Error('Enter a server URL with only a host and optional port.');
  const host = authority[2].toLowerCase();
  if (!host.startsWith('[') && !host.split('.').every(label => DNS_LABEL.test(label))) {
    throw new Error('Enter a valid server hostname.');
  }
  let url: URL;
  try { url = new URL(candidate); }
  catch { throw new Error('Enter a valid server hostname and port.'); }
  if (url.hostname !== host || (authority[3] && authority[3].startsWith('0'))) {
    throw new Error('Enter the server hostname or a standard IP address.');
  }
  if (url.protocol === 'http:' && host !== 'localhost' && host !== '127.0.0.1' && host !== '[::1]'
    && !(allowPrivateHttp && isPrivateIp(host))) {
    throw new Error('Use HTTPS or enable HTTP for a private IPv4 address.');
  }
  return url.origin;
}

export function validateConnection(value: Connection): Connection {
  const serverUrl = validateServerUrl(value.serverUrl, value.allowPrivateHttp === true);
  const { token } = value;
  if (token.length < MIN_TOKEN_LENGTH || token.length > MAX_TOKEN_LENGTH
    || !/^[a-zA-Z0-9._~+/-]+=*$/.test(token)
    || /\s/.test(token)) {
    throw new Error('Enter a valid daemon bearer token.');
  }
  return { serverUrl, token, allowPrivateHttp: value.allowPrivateHttp === true };
}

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

const HEXTET = /^[0-9a-f]{1,4}$/;
const IPV6_GROUPS = 8;

// Dotted IPv4-in-IPv6 forms are rejected: a private IPv4 address has its own literal.
function ipv6Groups(host: string): number[] | null {
  const halves = host.split('::');
  if (halves.length > 2) return null;
  const head = halves[0] ? halves[0].split(':') : [];
  const tail = halves[1] ? halves[1].split(':') : [];
  const count = head.length + tail.length;
  // "::" stands for at least one zero group.
  if (halves.length === 1 ? count !== IPV6_GROUPS : count >= IPV6_GROUPS) return null;
  if (![...head, ...tail].every(group => HEXTET.test(group))) return null;
  const zeros = Array<string>(IPV6_GROUPS - count).fill('0');
  return [...head, ...zeros, ...tail].map(group => parseInt(group, 16));
}

/** RFC 1918 and carrier-grade NAT IPv4, RFC 4193 IPv6 (Tailscale uses fd7a:115c:a1e0::/48) and ::1. */
export function isPrivateIp(value: string): boolean {
  const host = value.toLowerCase().replace(/^\[(.*)\]$/, '$1');
  if (host.includes(':')) {
    const groups = ipv6Groups(host);
    if (!groups) return false;
    const loopback = groups[7] === 1 && groups.slice(0, 7).every(group => group === 0);
    return loopback || (groups[0] & 0xfe00) === 0xfc00;
  }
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
    throw new Error('Use HTTPS or enable HTTP for a private or Tailscale IP address.');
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

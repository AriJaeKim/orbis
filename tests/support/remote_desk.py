"""Remote-desktop link check for the phone companion's "Remote into desktop" button (docs/REMOTE.md).

It accepts exactly two kinds of link:
  rdp://full%20address=s:<host>[:port]     Windows App; <host> is the PC's full Tailscale name
                                           (<pc>.<tailnet>.ts.net) or a Tailscale address in 100.64.0.0/10,
                                           and the port, when given, is 1-65535
  https://remotedesktop.google.com/access  Chrome Remote Desktop
and refuses everything else: any other scheme, setting or host; a user name, a password or a gateway; a short name
(on public Wi-Fi it can reach a different machine); a query or a fragment; spaces, control or non-ASCII characters;
links over 512 characters; and the words password, passwd, pwd, token, key, secret, authorization and config, also
when they are percent-encoded once or twice.

Read only, and offline: it never opens the link, connects to or resolves the host, runs tailscale, reads the
registry or a file, or changes the firewall, Remote Desktop, power or Tailscale settings. It never stores, logs or
echoes the link: a reason names what is wrong, never the text that is.

  python -I -X utf8 remote_desk.py check "rdp://full%20address=s:pc.tail1234.ts.net"
  python -I -X utf8 remote_desk.py check --json -       the link from stdin (keeps it out of shell history)
Exit status: 0 accepted; 1 refused; 2 bad usage.

From Python: validate_link(link) -> (ok, kind, reason); kind is 'rdp' or 'crd' when ok, else None.
"""
import argparse
import ipaddress
import json
import re
import sys
from urllib.parse import unquote

# Bump together with LinkCheck.RULES when the validation contract changes.
RULES = 1
MAX_LEN = 512
RDP_PREFIX = 'rdp://full%20address=s:'
CRD_LINKS = ('https://remotedesktop.google.com/access', 'https://remotedesktop.google.com/access/')
TAILSCALE_NET = ipaddress.IPv4Network('100.64.0.0/10')
QUAD100 = ipaddress.IPv4Address('100.100.100.100')
CREDENTIAL_WORDS = ('password', 'passwd', 'pwd', 'token', 'key', 'secret', 'authorization', 'config')
_WORDS = re.compile(r'(?<![a-z0-9])(%s)(?![a-z0-9])' % '|'.join(CREDENTIAL_WORDS))
_LABEL = re.compile(r'[a-z0-9](?:[a-z0-9-]{0,61}[a-z0-9])?\Z')
_IPV4 = re.compile(r'(?:0|[1-9][0-9]{0,2})(?:\.(?:0|[1-9][0-9]{0,2})){3}\Z')
_PORT = re.compile(r'[1-9][0-9]{0,4}\Z')
USE_TAILSCALE = "use the PC's full Tailscale name (<pc>.<tailnet>.ts.net) or its 100. address"


def validate_link(link):
    """(ok, kind, reason) for one link. Never raises; the reason never quotes the link."""
    if not isinstance(link, str):
        return False, None, 'the link is not text'
    if not link:
        return False, None, 'the link is empty'
    if len(link) > MAX_LEN:
        return False, None, 'the link is longer than %d characters' % MAX_LEN
    if ' ' in link:
        return False, None, "the link contains a space (write the one in 'full address' as %20)"
    if any(not 0x21 <= ord(ch) <= 0x7e for ch in link):
        return False, None, 'the link contains a control or non-ASCII character'
    decoded = unquote(unquote(link)).lower()
    word = _WORDS.search(decoded)
    if word:
        return False, None, "the link contains the word '%s'" % word.group(1)
    scheme, sep, _ = link.partition('://')
    scheme = scheme.lower()
    if sep and scheme == 'rdp':
        return _check_rdp(link)
    if sep and scheme == 'https':
        if link in CRD_LINKS:
            return True, 'crd', 'Chrome Remote Desktop'
        return False, None, 'the only https link accepted is https://remotedesktop.google.com/access'
    return False, None, 'only rdp:// links and https://remotedesktop.google.com/access are accepted'


def _check_rdp(link):
    if not link.lower().startswith(RDP_PREFIX):
        return False, None, 'an rdp:// link must start with rdp://full%20address=s: and hold nothing else'
    value = link[len(RDP_PREFIX):]
    if not value:
        return False, None, 'the link has no PC address; ' + USE_TAILSCALE
    if '&' in value or '?' in value or '#' in value:
        return False, None, "the link has settings besides 'full address'; only the PC's address is accepted"
    if '@' in value or '\\' in value:
        return False, None, 'the link names a user; leave the user name to Windows App'
    if '%' in value or '/' in value:
        return False, None, "the PC's address may not be encoded or hold a path; " + USE_TAILSCALE
    if value.count(':') > 1 or value.startswith('['):
        return False, None, 'IPv6 addresses are not accepted; ' + USE_TAILSCALE
    host, colon, port = value.partition(':')
    if colon and not (_PORT.match(port) and int(port) <= 65535):
        return False, None, 'the port must be a number from 1 to 65535'
    host = host.lower()
    if not host:
        return False, None, 'the link has no PC address; ' + USE_TAILSCALE
    if _IPV4.match(host):
        try:
            addr = ipaddress.IPv4Address(host)
        except ValueError:
            return False, None, 'the address is not a valid IPv4 address'
        if addr == QUAD100:
            return False, None, "100.100.100.100 is Tailscale's own DNS address, not a PC"
        if addr not in TAILSCALE_NET:
            return False, None, 'the address is not a Tailscale address (100.64.0.0/10); ' + USE_TAILSCALE
        return True, 'rdp', 'Remote Desktop to a Tailscale address'
    labels = host.split('.')
    if len(labels) == 1:
        return False, None, 'a short PC name can reach a different machine on public Wi-Fi; ' + USE_TAILSCALE
    if labels[-2:] != ['ts', 'net']:
        return False, None, 'the name is not a Tailscale name; ' + USE_TAILSCALE
    if len(labels) != 4 or not all(_LABEL.match(lb) for lb in labels[:2]):
        return False, None, 'a Tailscale name must be <pc>.<tailnet>.ts.net; ' + USE_TAILSCALE
    return True, 'rdp', 'Remote Desktop to a Tailscale name'


def main(argv=None):
    ap = argparse.ArgumentParser(prog='remote_desk.py', description='Check a remote-desktop link (docs/REMOTE.md).')
    sub = ap.add_subparsers(dest='cmd', required=True)
    chk = sub.add_parser('check', help='check one link; - reads it from stdin')
    chk.add_argument('link')
    chk.add_argument('--json', action='store_true')
    a = ap.parse_args(argv)
    link = a.link
    if link == '-':
        link = sys.stdin.read(MAX_LEN + 3).rstrip('\r\n')
    ok, kind, reason = validate_link(link)
    if a.json:
        print(json.dumps({'ok': ok, 'kind': kind, 'reason': reason}))
    else:
        print(('accepted: ' if ok else 'refused: ') + reason)
    return 0 if ok else 1


if __name__ == '__main__':
    sys.exit(main())

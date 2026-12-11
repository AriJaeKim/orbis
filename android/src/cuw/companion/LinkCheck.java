package cuw.companion;

import java.io.ByteArrayOutputStream;
import java.nio.charset.StandardCharsets;
import java.util.Locale;
import java.util.regex.Matcher;
import java.util.regex.Pattern;

/**
 * The phone's copy of the PC's link check, usage-ledger/scripts/remote_desk.py validate_link (docs/REMOTE.md): the
 * same links pass, for the same reasons, word for word. tests/test_android_linkcheck.py runs it over every case in
 * tests/fixtures/remote_links.json and compares it with the Python check.
 *
 * <p>Pure Java with no Android imports, so it also runs on a desktop JVM. It never opens, resolves, stores or logs
 * the link, and a reason names what is wrong, never the text that is.
 */
public final class LinkCheck {
    /** Bump with remote_desk.RULES when the validation contract changes. */
    public static final int RULES = 1;
    public static final int MAX_LEN = 512;
    public static final String RDP_PREFIX = "rdp://full%20address=s:";
    /** The port a bare PC name or address gets: Remote Desktop's own. */
    public static final String DEFAULT_PORT = "3389";
    /** Why the app refuses a link the PC's check accepts: v0 opens Windows App only. */
    public static final String RDP_ONLY =
            "this app opens Windows App links (rdp://) only; open Chrome Remote Desktop from its own app";
    /** Why Save refuses a bare PC name or address with a space inside: the check's own reason for one means %20. */
    public static final String BARE_SPACE =
            "the PC's name or address contains a space or a line break; type just the name or just the address";
    /** What fromInput drops around what the owner typed: spaces, tabs and line breaks, and nothing else. */
    private static final String AROUND = " \t\r\n";

    private static final String[] CRD_LINKS = {
        "https://remotedesktop.google.com/access", "https://remotedesktop.google.com/access/"};
    private static final String[] CREDENTIAL_WORDS = {
        "password", "passwd", "pwd", "token", "key", "secret", "authorization", "config"};
    // Unsigned IPv4 values: 100.64.0.0/10 and Tailscale's 100.100.100.100 DNS address.
    private static final long TAILSCALE_NET = 0x64400000L;
    private static final long TAILSCALE_MASK = 0xffc00000L;
    private static final long QUAD100 = 0x64646464L;
    private static final Pattern WORDS =
            Pattern.compile("(?<![a-z0-9])(" + String.join("|", CREDENTIAL_WORDS) + ")(?![a-z0-9])");
    private static final Pattern LABEL = Pattern.compile("[a-z0-9](?:[a-z0-9-]{0,61}[a-z0-9])?");
    private static final Pattern IPV4 = Pattern.compile("(?:0|[1-9][0-9]{0,2})(?:\\.(?:0|[1-9][0-9]{0,2})){3}");
    private static final Pattern PORT = Pattern.compile("[1-9][0-9]{0,4}");
    private static final String USE_TAILSCALE =
            "use the PC's full Tailscale name (<pc>.<tailnet>.ts.net) or its 100. address";

    private LinkCheck() {
    }

    /** One check's answer: kind is "rdp" or "crd" when ok, else null. */
    public static final class Result {
        public final boolean ok;
        public final String kind;
        public final String reason;

        Result(boolean ok, String kind, String reason) {
            this.ok = ok;
            this.kind = kind;
            this.reason = reason;
        }
    }

    /** validate_link: never throws; the reason never quotes the link. */
    public static Result validate(String link) {
        if (link == null) {
            return refused("the link is not text");
        }
        if (link.isEmpty()) {
            return refused("the link is empty");
        }
        if (link.codePointCount(0, link.length()) > MAX_LEN) {
            return refused("the link is longer than " + MAX_LEN + " characters");
        }
        if (link.indexOf(' ') >= 0) {
            return refused("the link contains a space (write the one in 'full address' as %20)");
        }
        for (int i = 0; i < link.length(); i++) {
            char ch = link.charAt(i);
            if (ch < 0x21 || ch > 0x7e) {
                return refused("the link contains a control or non-ASCII character");
            }
        }
        String decoded = unquote(unquote(link)).toLowerCase(Locale.ROOT);
        Matcher word = WORDS.matcher(decoded);
        if (word.find()) {
            return refused("the link contains the word '" + word.group(1) + "'");
        }
        int sep = link.indexOf("://");
        String scheme = (sep < 0 ? link : link.substring(0, sep)).toLowerCase(Locale.ROOT);
        if (sep >= 0 && scheme.equals("rdp")) {
            return checkRdp(link);
        }
        if (sep >= 0 && scheme.equals("https")) {
            for (String crd : CRD_LINKS) {
                if (crd.equals(link)) {
                    return new Result(true, "crd", "Chrome Remote Desktop");
                }
            }
            return refused("the only https link accepted is https://remotedesktop.google.com/access");
        }
        return refused("only rdp:// links and https://remotedesktop.google.com/access are accepted");
    }

    /** What the button opens: validate's answer, except that v0 refuses Chrome Remote Desktop's link (RDP_ONLY). */
    public static Result checkForApp(String link) {
        Result result = validate(link);
        if (result.ok && !"rdp".equals(result.kind)) {
            return refused(RDP_ONLY);
        }
        return result;
    }

    /**
     * The link to check for what the owner typed. Spaces, tabs and line breaks around it are dropped (any other
     * character stays, for the check to refuse). Text holding "://" is then a full link and is kept as it is.
     * Anything else is a bare PC name or address, with an optional port, and becomes rdp://full%20address=s:HOST:3389
     * (or HOST:PORT), the form docs/REMOTE.md shows. The check then decides.
     */
    public static String fromInput(String input) {
        String text = strip(input);
        if (text.isEmpty() || text.contains("://")) {
            return text;
        }
        return RDP_PREFIX + (text.indexOf(':') < 0 ? text + ":" + DEFAULT_PORT : text);
    }

    /**
     * What Save checks for what the owner typed: checkForApp on fromInput's link, except that a bare name or address
     * with a space, tab or line break inside gets BARE_SPACE (validate's reason for a space is about a full link).
     */
    public static Result checkInput(String input) {
        String text = strip(input);
        if (!text.contains("://")) {
            for (int i = 0; i < text.length(); i++) {
                if (AROUND.indexOf(text.charAt(i)) >= 0) {
                    return refused(BARE_SPACE);
                }
            }
        }
        return checkForApp(fromInput(input));
    }

    /**
     * The form to save and open for a link checkForApp accepts: rdp://full%20address=s: in lower case, then the rest
     * as it is. Android matches an intent's scheme case-sensitively, so RDP:// would never reach Windows App; the
     * check compares the prefix ignoring case, so its answer stays the same. Any other link comes back as it is.
     */
    public static String canonical(String link) {
        Result check = checkForApp(link);
        if (check.ok && "rdp".equals(check.kind)) {
            return RDP_PREFIX + link.substring(RDP_PREFIX.length());
        }
        return link;
    }

    private static String strip(String input) {
        if (input == null) {
            return "";
        }
        int from = 0;
        int to = input.length();
        while (from < to && AROUND.indexOf(input.charAt(from)) >= 0) {
            from++;
        }
        while (to > from && AROUND.indexOf(input.charAt(to - 1)) >= 0) {
            to--;
        }
        return input.substring(from, to);
    }

    private static Result checkRdp(String link) {
        if (!link.toLowerCase(Locale.ROOT).startsWith(RDP_PREFIX)) {
            return refused("an rdp:// link must start with rdp://full%20address=s: and hold nothing else");
        }
        String value = link.substring(RDP_PREFIX.length());
        if (value.isEmpty()) {
            return refused("the link has no PC address; " + USE_TAILSCALE);
        }
        if (has(value, '&') || has(value, '?') || has(value, '#')) {
            return refused("the link has settings besides 'full address'; only the PC's address is accepted");
        }
        if (has(value, '@') || has(value, '\\')) {
            return refused("the link names a user; leave the user name to Windows App");
        }
        if (has(value, '%') || has(value, '/')) {
            return refused("the PC's address may not be encoded or hold a path; " + USE_TAILSCALE);
        }
        if (value.indexOf(':') != value.lastIndexOf(':') || value.startsWith("[")) {
            return refused("IPv6 addresses are not accepted; " + USE_TAILSCALE);
        }
        int colon = value.indexOf(':');
        String host = colon < 0 ? value : value.substring(0, colon);
        if (colon >= 0) {
            String port = value.substring(colon + 1);
            if (!(PORT.matcher(port).matches() && Integer.parseInt(port) <= 65535)) {
                return refused("the port must be a number from 1 to 65535");
            }
        }
        host = host.toLowerCase(Locale.ROOT);
        if (host.isEmpty()) {
            return refused("the link has no PC address; " + USE_TAILSCALE);
        }
        if (IPV4.matcher(host).matches()) {
            return checkAddress(host.split("\\."));
        }
        String[] labels = host.split("\\.", -1);
        int n = labels.length;
        if (n == 1) {
            return refused("a short PC name can reach a different machine on public Wi-Fi; " + USE_TAILSCALE);
        }
        if (!(labels[n - 2].equals("ts") && labels[n - 1].equals("net"))) {
            return refused("the name is not a Tailscale name; " + USE_TAILSCALE);
        }
        if (n != 4 || !LABEL.matcher(labels[0]).matches() || !LABEL.matcher(labels[1]).matches()) {
            return refused("a Tailscale name must be <pc>.<tailnet>.ts.net; " + USE_TAILSCALE);
        }
        return new Result(true, "rdp", "Remote Desktop to a Tailscale name");
    }

    /** Four dotted decimal parts without leading zeros (IPV4 matched): Python's ipaddress checks, by hand. */
    private static Result checkAddress(String[] parts) {
        int[] octet = new int[4];
        for (int i = 0; i < 4; i++) {
            octet[i] = Integer.parseInt(parts[i]);
            if (octet[i] > 255) {
                return refused("the address is not a valid IPv4 address");
            }
        }
        long address = ((long) octet[0] << 24) | ((long) octet[1] << 16) | ((long) octet[2] << 8) | octet[3];
        if (address == QUAD100) {
            return refused("100.100.100.100 is Tailscale's own DNS address, not a PC");
        }
        if ((address & TAILSCALE_MASK) != TAILSCALE_NET) {
            return refused("the address is not a Tailscale address (100.64.0.0/10); " + USE_TAILSCALE);
        }
        return new Result(true, "rdp", "Remote Desktop to a Tailscale address");
    }

    private static Result refused(String reason) {
        return new Result(false, null, reason);
    }

    private static boolean has(String text, char ch) {
        return text.indexOf(ch) >= 0;
    }

    /**
     * Python's urllib.parse.unquote(text): each run of ASCII characters has its %XX escapes turned into bytes and is
     * decoded as UTF-8, a bad sequence becoming U+FFFD; replacement counts may differ from Python for malformed UTF-8.
     * Validation results are checked against Python; other characters, and a % without two hex digits after it,
     * stay as they are.
     */
    static String unquote(String text) {
        if (text.indexOf('%') < 0) {
            return text;
        }
        StringBuilder out = new StringBuilder(text.length());
        int i = 0;
        while (i < text.length()) {
            boolean ascii = text.charAt(i) < 0x80;
            int j = i;
            while (j < text.length() && (text.charAt(j) < 0x80) == ascii) {
                j++;
            }
            if (ascii) {
                out.append(new String(unquoteToBytes(text, i, j), StandardCharsets.UTF_8));
            } else {
                out.append(text, i, j);
            }
            i = j;
        }
        return out.toString();
    }

    private static byte[] unquoteToBytes(String text, int from, int to) {
        ByteArrayOutputStream out = new ByteArrayOutputStream(to - from);
        for (int i = from; i < to; i++) {
            char ch = text.charAt(i);
            if (ch == '%' && i + 2 < to && isHex(text.charAt(i + 1)) && isHex(text.charAt(i + 2))) {
                out.write(Character.digit(text.charAt(i + 1), 16) * 16 + Character.digit(text.charAt(i + 2), 16));
                i += 2;
            } else {
                out.write(ch);
            }
        }
        return out.toByteArray();
    }

    private static boolean isHex(char ch) {
        return (ch >= '0' && ch <= '9') || (ch >= 'a' && ch <= 'f') || (ch >= 'A' && ch <= 'F');
    }
}

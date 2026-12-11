package cuw.companion;

import java.io.BufferedReader;
import java.io.IOException;
import java.io.InputStreamReader;
import java.nio.charset.StandardCharsets;
import java.util.Objects;

/**
 * tests/test_android_linkcheck.py's way into LinkCheck on a desktop JVM. Each stdin line is a command and the input
 * as hex UTF-8, and each answer is one stdout line, also in hex, so no console code page can change the text:
 *
 * <pre>
 *   check HEX | app HEX | input HEX | null   -&gt;  OK KIND HEXREASON    (OK 1 or 0, KIND rdp, crd or -)
 *   build HEX | canon HEX                    -&gt;  HEXLINK
 *   rules | fixtures                         -&gt;  RULES | count (asserts generated fixture results)
 * </pre>
 */
public final class LinkCheckCli {
    private LinkCheckCli() {
    }

    public static void main(String[] args) throws IOException {
        BufferedReader in = new BufferedReader(new InputStreamReader(System.in, StandardCharsets.US_ASCII));
        StringBuilder out = new StringBuilder();
        for (String line = in.readLine(); line != null; line = in.readLine()) {
            String[] parts = line.split(" ", -1);
            String text = parts.length > 1 ? unhex(parts[1]) : null;
            switch (parts[0]) {
                case "rules":
                    out.append(LinkCheck.RULES);
                    break;
                case "fixtures":
                    if (LinkFixtures.RULES != LinkCheck.RULES) {
                        throw new AssertionError("fixture RULES mismatch");
                    }
                    for (String[] row : LinkFixtures.CASES) {
                        LinkCheck.Result result = LinkCheck.validate(row[0]);
                        if (result.ok != row[1].equals("1") || !Objects.equals(result.kind, row[2])
                                || !result.reason.equals(row[3])) {
                            throw new AssertionError("generated fixture mismatch");
                        }
                    }
                    out.append(LinkFixtures.CASES.length);
                    break;
                case "check":
                case "null":
                    out.append(answer(LinkCheck.validate(text)));
                    break;
                case "app":
                    out.append(answer(LinkCheck.checkForApp(text)));
                    break;
                case "build":
                    out.append(hex(LinkCheck.fromInput(text)));
                    break;
                case "input":
                    out.append(answer(LinkCheck.checkInput(text)));
                    break;
                case "canon":
                    out.append(hex(LinkCheck.canonical(text)));
                    break;
                default:
                    out.append("unknown command");
            }
            out.append('\n');
        }
        System.out.print(out);
        System.out.flush();
    }

    private static String answer(LinkCheck.Result r) {
        return (r.ok ? "1" : "0") + " " + (r.kind == null ? "-" : r.kind) + " " + hex(r.reason);
    }

    private static String hex(String text) {
        StringBuilder sb = new StringBuilder();
        for (byte b : text.getBytes(StandardCharsets.UTF_8)) {
            sb.append(String.format("%02x", b & 0xff));
        }
        return sb.toString();
    }

    private static String unhex(String hex) {
        byte[] bytes = new byte[hex.length() / 2];
        for (int i = 0; i < bytes.length; i++) {
            bytes[i] = (byte) Integer.parseInt(hex.substring(2 * i, 2 * i + 2), 16);
        }
        return new String(bytes, StandardCharsets.UTF_8);
    }
}

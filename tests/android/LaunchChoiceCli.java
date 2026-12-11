package cuw.companion;

import java.io.BufferedReader;
import java.io.IOException;
import java.io.InputStreamReader;
import java.nio.charset.StandardCharsets;
import java.util.Arrays;
import java.util.Objects;
import java.util.function.Function;
import java.util.function.Supplier;

/**
 * tests/test_android_launch_choice.py's way into LaunchChoice and SelfTest on a desktop JVM. Each stdin line is a
 * command with its arguments; text goes in and out as hex UTF-8 ("-" for null), so no console code page changes it:
 *
 * <pre>
 *   parse HEX|-                 -&gt;  ANSWER
 *   store ANSWER                -&gt;  HEX|-
 *   ask ANSWER 1|0              -&gt;  1|0
 *   tap ANSWER HEX|-            -&gt;  ACTION HEXURI|- HEXREASON|-
 *   tap-with CHECK ANSWER HEX|-  -&gt;  ACTION HEXURI|- HEXREASON|- SEEN   (or "escaped NAME")
 *   save-with CHECK HEX|-        -&gt;  CHECKFAILED HEXLINK|- HEXREASON|- SEEN   (or "escaped NAME")
 *   selftest VARIANT            -&gt;  PASSED PROBLEMS CHECKS TOTAL FAILED RULESMATCH
 * </pre>
 *
 * VARIANT runs SelfTest over LinkFixtures as generated (as-is) or changed one way: flip-reason, flip-ok, flip-kind,
 * rules (another RULES), empty, short-row, null-row, null-reason, null-link, error-row (the check throws Errors on
 * two rows, as ICU failing LinkCheck's static patterns or a regex overflowing the stack would) or crashed
 * (SelfTest.crashed(), what MainActivity keeps when the run itself throws).
 *
 * <p>CHECK is the check tap-with and save-with use in place of LinkCheck's: real (LaunchChoice.LINK_CHECK), init (a
 * class whose static initializer throws, as LinkCheck's would if ICU refused a pattern: the JVM throws
 * ExceptionInInitializerError on its first use and NoClassDefFoundError on every later one, within this process),
 * stack (StackOverflowError), runtime (IllegalStateException) or oom (OutOfMemoryError, which must not be swallowed).
 * SEEN names the last throwable the check threw on that line, "-" when none: it shows the check was really reached.
 */
public final class LaunchChoiceCli {
    /** The simple name of what the check threw on the current line, or null. */
    private static String seen;

    private LaunchChoiceCli() {
    }

    /** A class LinkCheck's way: its static patterns compile when it is first used, and here that compile fails. */
    private static final class BrokenPatterns {
        static final java.util.regex.Pattern WORDS = compile();

        private static java.util.regex.Pattern compile() {
            throw new java.util.regex.PatternSyntaxException("ICU refused the pattern", "(?<![a-z0-9])", 0);
        }

        static LinkCheck.Result use() {
            return WORDS == null ? null : null;
        }
    }

    /** The check in place of LinkCheck's, recording what each call threw before it goes on up. */
    private static LaunchChoice.Rules rules(String name) {
        if ("real".equals(name)) {
            return LaunchChoice.LINK_CHECK;
        }
        Supplier<LinkCheck.Result> fail;
        switch (name) {
            case "init":
                fail = BrokenPatterns::use;
                break;
            case "stack":
                fail = () -> {
                    throw new StackOverflowError();
                };
                break;
            case "runtime":
                fail = () -> {
                    throw new IllegalStateException("broken");
                };
                break;
            case "oom":
                fail = () -> {
                    throw new OutOfMemoryError("test");
                };
                break;
            default:
                throw new IllegalArgumentException("unknown check " + name);
        }
        return new LaunchChoice.Rules() {
            @Override
            public LinkCheck.Result checkForApp(String link) {
                return call(fail);
            }

            @Override
            public LinkCheck.Result checkInput(String input) {
                return call(fail);
            }

            @Override
            public String fromInput(String input) {
                call(fail);
                return input;
            }

            @Override
            public String canonical(String link) {
                call(fail);
                return link;
            }
        };
    }

    private static LinkCheck.Result call(Supplier<LinkCheck.Result> fail) {
        try {
            return fail.get();
        } catch (RuntimeException | Error e) {
            seen = e.getClass().getSimpleName();
            throw e;
        }
    }

    private static String tapWith(String[] parts) {
        seen = null;
        try {
            LaunchChoice.Tap tap = LaunchChoice.tap(Integer.parseInt(parts[2]), unhex(parts[3]), rules(parts[1]));
            return tap.action + " " + hex(tap.uri) + " " + hex(tap.reason) + " " + (seen == null ? "-" : seen);
        } catch (OutOfMemoryError e) {
            return "escaped " + e.getClass().getSimpleName();
        }
    }

    private static String saveWith(String[] parts) {
        seen = null;
        try {
            LaunchChoice.Save save = LaunchChoice.save(unhex(parts[2]), rules(parts[1]));
            return (save.checkFailed ? "1" : "0") + " " + hex(save.link) + " " + hex(save.reason) + " "
                    + (seen == null ? "-" : seen);
        } catch (OutOfMemoryError e) {
            return "escaped " + e.getClass().getSimpleName();
        }
    }

    public static void main(String[] args) throws IOException {
        BufferedReader in = new BufferedReader(new InputStreamReader(System.in, StandardCharsets.US_ASCII));
        StringBuilder out = new StringBuilder();
        for (String line = in.readLine(); line != null; line = in.readLine()) {
            String[] parts = line.split(" ", -1);
            switch (parts[0]) {
                case "parse":
                    out.append(LaunchChoice.parse(unhex(parts[1])));
                    break;
                case "store":
                    out.append(hex(LaunchChoice.store(Integer.parseInt(parts[1]))));
                    break;
                case "ask":
                    out.append(LaunchChoice.ask(Integer.parseInt(parts[1]), "1".equals(parts[2])) ? "1" : "0");
                    break;
                case "tap":
                    LaunchChoice.Tap tap = LaunchChoice.tap(Integer.parseInt(parts[1]), unhex(parts[2]));
                    out.append(tap.action).append(' ').append(hex(tap.uri)).append(' ').append(hex(tap.reason));
                    break;
                case "tap-with":
                    out.append(tapWith(parts));
                    break;
                case "save-with":
                    out.append(saveWith(parts));
                    break;
                case "selftest":
                    out.append(selfTest(parts[1]));
                    break;
                default:
                    out.append("unknown command");
            }
            out.append('\n');
        }
        System.out.print(out);
        System.out.flush();
    }

    private static String selfTest(String variant) {
        String[][] cases = new String[LinkFixtures.CASES.length][];
        for (int i = 0; i < cases.length; i++) {
            cases[i] = Arrays.copyOf(LinkFixtures.CASES[i], LinkFixtures.CASES[i].length);
        }
        int rules = LinkFixtures.RULES;
        Function<String, LinkCheck.Result> check = LinkCheck::validate;
        switch (variant) {
            case "as-is":
                break;
            case "flip-reason":
                cases[0][3] = cases[0][3] + ".";
                break;
            case "flip-ok":
                cases[1][1] = "1".equals(cases[1][1]) ? "0" : "1";
                break;
            case "flip-kind":
                cases[2][2] = cases[2][2] == null ? "rdp" : null;
                break;
            case "rules":
                rules = LinkFixtures.RULES + 1;
                break;
            case "empty":
                cases = new String[0][];
                break;
            case "short-row":
                cases[3] = Arrays.copyOf(cases[3], 3);
                break;
            case "null-row":
                cases[4] = null;
                break;
            case "null-reason":
                cases[5][3] = null;
                break;
            case "null-link":
                cases[6][0] = null;  // validate(null) is a refusal, so a row expecting a pass now fails
                break;
            case "error-row":
                String overflow = cases[7][0];
                String broken = cases[8][0];
                check = link -> {
                    if (Objects.equals(link, overflow)) {
                        throw new StackOverflowError();
                    }
                    if (Objects.equals(link, broken)) {
                        throw new ExceptionInInitializerError("ICU refused a pattern");
                    }
                    return LinkCheck.validate(link);
                };
                break;
            case "crashed":
                return render(SelfTest.crashed());
            default:
                return "unknown variant";
        }
        return render(SelfTest.run(cases, rules, check));
    }

    private static String render(SelfTest result) {
        return (result.passed() ? "1" : "0") + " " + result.problems() + " " + result.checks() + " " + result.total
                + " " + result.failed + " " + (result.rulesMatch ? "1" : "0");
    }

    private static String hex(String text) {
        if (text == null) {
            return "-";
        }
        StringBuilder sb = new StringBuilder();
        for (byte b : text.getBytes(StandardCharsets.UTF_8)) {
            sb.append(String.format("%02x", b & 0xff));
        }
        return sb.toString();
    }

    private static String unhex(String hex) {
        if ("-".equals(hex)) {
            return null;
        }
        byte[] bytes = new byte[hex.length() / 2];
        for (int i = 0; i < bytes.length; i++) {
            bytes[i] = (byte) Integer.parseInt(hex.substring(2 * i, 2 * i + 2), 16);
        }
        return new String(bytes, StandardCharsets.UTF_8);
    }
}

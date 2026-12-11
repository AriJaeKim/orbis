package cuw.companion;

import java.util.Objects;
import java.util.function.Function;

/**
 * The link check's self-test on this phone. Android's regular expressions are ICU, not the desktop JDK's, so the JVM
 * tests cannot prove LinkCheck here. The build turns tests/fixtures/remote_links.json into LinkFixtures (the PC's own
 * remote_desk.validate_link answers, by tests/generate_link_fixtures.py) and MainActivity runs this at launch, off
 * the main thread. It compares LinkCheck.validate, not checkForApp: the button's own refusal of Chrome Remote Desktop
 * links is a separate rule and no failure. Pure Java: no Android, no storage, no link of the owner's.
 */
final class SelfTest {
    /** Rows in the array, and rows whose (ok, kind, reason) differ from the PC's answer. */
    final int total;
    final int failed;
    /** The array was made for this LinkCheck.RULES. */
    final boolean rulesMatch;
    /** The run itself threw, so no row was checked: the note counts it as one failed check of one. */
    final boolean crashed;

    private SelfTest(int total, int failed, boolean rulesMatch, boolean crashed) {
        this.total = total;
        this.failed = failed;
        this.rulesMatch = rulesMatch;
        this.crashed = crashed;
    }

    /** Checks every row (link, ok "1" or "0", kind or null, exact reason); a row that throws counts as failed. */
    static SelfTest run(String[][] cases, int rules) {
        return run(cases, rules, LinkCheck::validate);
    }

    /** run with another check in place of LinkCheck.validate, so the JVM tests can make a row throw an Error. */
    static SelfTest run(String[][] cases, int rules, Function<String, LinkCheck.Result> check) {
        int failed = 0;
        for (String[] row : cases) {
            if (!passes(row, check)) {
                failed++;
            }
        }
        return new SelfTest(cases.length, failed, rules == LinkCheck.RULES, false);
    }

    /** The answer when the self-test itself could not finish (MainActivity's thread caught it): a failure. */
    static SelfTest crashed() {
        return new SelfTest(0, 0, false, true);
    }

    private static boolean passes(String[] row, Function<String, LinkCheck.Result> check) {
        if (row == null || row.length != 4 || row[3] == null) {
            return false;
        }
        try {
            LinkCheck.Result result = check.apply(row[0]);
            return result.ok == "1".equals(row[1]) && Objects.equals(result.kind, row[2])
                    && result.reason.equals(row[3]);
        } catch (RuntimeException | Error e) {
            // An Error too: ICU failing to compile LinkCheck's patterns (ExceptionInInitializerError, then
            // NoClassDefFoundError) or a regex overflowing the stack is exactly what this test is here to find.
            return false;
        }
    }

    /** True only when every row matched, the array is not empty and its RULES is this check's. */
    boolean passed() {
        return problems() == 0;
    }

    /** What the note counts: failed rows, plus one for a RULES mismatch and one for an empty array (1 if crashed). */
    int problems() {
        if (crashed) {
            return 1;
        }
        return failed + (rulesMatch ? 0 : 1) + (total == 0 ? 1 : 0);
    }

    /** The checks the note counts against: every row plus the RULES check (1 if crashed). */
    int checks() {
        return crashed ? 1 : total + 1;
    }
}

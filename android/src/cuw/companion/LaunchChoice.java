package cuw.companion;

import java.util.function.Supplier;

/**
 * What a tap on "Remote into desktop" does, and the one-time question after the first hand-off: "Did Windows App open
 * your PC?". The answer is saved on this phone only (LinkStore). Yes keeps the hand-off. No makes the button open
 * Windows App itself, with no link and no rdp:// URI, and say to tap the PC there; that works with no link saved. An
 * unanswered question is never taken as Yes: it is asked again after the next hand-off. Pure Java, so the JVM tests
 * run every path; MainActivity only carries the result out.
 */
final class LaunchChoice {
    /** The saved answer. */
    static final int UNANSWERED = 0;
    static final int OPENED = 1;
    static final int NOT_OPENED = 2;
    /** What the tap does. */
    static final int SET_LINK = 0;
    static final int HAND_OFF = 1;
    static final int WINDOWS_APP = 2;
    static final int REFUSED = 3;
    /** The link check itself could not run (see guarded): nothing is handed off, and the tap says so. */
    static final int CHECK_FAILED = 4;
    /** How LinkStore keeps the answer. Anything else reads as unanswered. */
    private static final String YES = "yes";
    private static final String NO = "no";

    /** One tap's outcome: the action, the canonical rdp:// link for HAND_OFF, the check's reason for REFUSED. */
    static final class Tap {
        final int action;
        final String uri;
        final String reason;

        private Tap(int action, String uri, String reason) {
            this.action = action;
            this.uri = uri;
            this.reason = reason;
        }
    }

    /** Save's outcome: the canonical link to store, or the check's reason; checkFailed when the check could not run. */
    static final class Save {
        final boolean checkFailed;
        final String link;
        final String reason;

        private Save(boolean checkFailed, String link, String reason) {
            this.checkFailed = checkFailed;
            this.link = link;
            this.reason = reason;
        }
    }

    /** The LinkCheck calls the tap and Save make, so the JVM tests can put a failing check in its place. */
    interface Rules {
        LinkCheck.Result checkForApp(String link);

        LinkCheck.Result checkInput(String input);

        String fromInput(String input);

        String canonical(String link);
    }

    /** LinkCheck itself: the only place this class names its methods, each one called only inside guarded. */
    static final Rules LINK_CHECK = new Rules() {
        @Override
        public LinkCheck.Result checkForApp(String link) {
            return LinkCheck.checkForApp(link);
        }

        @Override
        public LinkCheck.Result checkInput(String input) {
            return LinkCheck.checkInput(input);
        }

        @Override
        public String fromInput(String input) {
            return LinkCheck.fromInput(input);
        }

        @Override
        public String canonical(String link) {
            return LinkCheck.canonical(link);
        }
    };

    private LaunchChoice() {
    }

    static int parse(String stored) {
        if (YES.equals(stored)) {
            return OPENED;
        }
        return NO.equals(stored) ? NOT_OPENED : UNANSWERED;
    }

    /** The stored form of a Yes or No; null for anything else, which is never saved. */
    static String store(int answer) {
        if (answer == OPENED) {
            return YES;
        }
        return answer == NOT_OPENED ? NO : null;
    }

    /** Ask only after a hand-off Windows App actually took, and only while there is no answer. */
    static boolean ask(int answer, boolean handedOff) {
        return handedOff && answer != OPENED && answer != NOT_OPENED;
    }

    /**
     * The tap, from the saved answer and the saved link (null when none). After a No it never looks at the link.
     * Otherwise the link is checked again on every tap (fail closed, Chrome Remote Desktop refused with its own
     * reason) and handed off in the lower-case form Android's intent matching needs. When the check itself cannot
     * run, the tap is CHECK_FAILED: no link goes out, and Windows App's own button still works.
     */
    static Tap tap(int answer, String link) {
        return tap(answer, link, LINK_CHECK);
    }

    /** tap with another check in place of LinkCheck's, so the JVM tests can make it throw. */
    static Tap tap(int answer, String link, Rules rules) {
        if (answer == NOT_OPENED) {
            return new Tap(WINDOWS_APP, null, null);
        }
        if (link == null) {
            return new Tap(SET_LINK, null, null);
        }
        Tap tap = guarded(() -> {
            LinkCheck.Result check = rules.checkForApp(link);
            if (!check.ok) {
                return new Tap(REFUSED, null, check.reason);
            }
            return new Tap(HAND_OFF, rules.canonical(link), null);
        });
        return tap != null ? tap : new Tap(CHECK_FAILED, null, null);
    }

    /** What Save does with what the owner typed: checkInput, then the canonical link to store, through guarded. */
    static Save save(String typed) {
        return save(typed, LINK_CHECK);
    }

    /** save with another check in place of LinkCheck's, so the JVM tests can make it throw. */
    static Save save(String typed, Rules rules) {
        Save save = guarded(() -> {
            LinkCheck.Result check = rules.checkInput(typed);
            if (!check.ok) {
                return new Save(false, null, check.reason);
            }
            return new Save(false, rules.canonical(rules.fromInput(typed)), null);
        });
        return save != null ? save : new Save(true, null, null);
    }

    /**
     * The one boundary around LinkCheck for the tap and Save: the call's answer, or null when the check itself
     * failed. LinkCheck compiles its patterns when its class is first used, with ICU's regular expressions on
     * Android; if that fails the first call throws ExceptionInInitializerError and every later one
     * NoClassDefFoundError (both LinkageError), and a regex can overflow the stack. Those, and any RuntimeException,
     * fail closed here instead of ending the app on the main thread. Any other Error, such as OutOfMemoryError, is
     * the VM's own trouble and goes on up.
     */
    static <T> T guarded(Supplier<T> call) {
        try {
            return call.get();
        } catch (RuntimeException | LinkageError | StackOverflowError e) {
            return null;
        }
    }
}

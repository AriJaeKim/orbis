package com.fleetwatch.app;

import java.util.Arrays;
import java.util.Collections;
import java.util.Objects;

public final class MicBridgeTest {
    private static final String HTTPS_SERVER = "https://fleet.example:8444";
    private static final String HTTPS_ORIGIN = "https://fleet.example:8444/";
    private static final String HTTPS_PAGE = "https://fleet.example:8444/#/orchestrator";
    private static final String CGNAT_SERVER = "http" + "://" + "100.64.0.1:8444";
    private static final String CGNAT_ORIGIN = CGNAT_SERVER + "/";
    private static final String CGNAT_PAGE = CGNAT_ORIGIN;
    private static final String VIDEO_RESOURCE = "android.webkit.resource.VIDEO_CAPTURE";
    private static final int GRANTED = 0;
    private static final int DENIED = -1;

    public static void main(String[] args) {
        testOriginGating();
        testPermissionDecisions();
        testRecordAudioGrantResult();
        testLanguageTagSanitization();
        testTranscriptBounds();
        testPayloadsAndDispatchScript();
        testJsonEscaping();
    }

    private static void testOriginGating() {
        expect(true, MicBridge.isTrustedRequestOrigin(HTTPS_SERVER, HTTPS_ORIGIN));
        expect(true, MicBridge.isTrustedRequestOrigin(HTTPS_SERVER, HTTPS_SERVER));
        expect(false, MicBridge.isTrustedRequestOrigin(HTTPS_SERVER, "https://fleet.example:8444/sub"));
        expect(false, MicBridge.isTrustedRequestOrigin(HTTPS_SERVER, "https://fleet.example:8444/?q=1"));
        expect(false, MicBridge.isTrustedRequestOrigin(HTTPS_SERVER, " " + HTTPS_ORIGIN));
        expect(false, MicBridge.isTrustedRequestOrigin(HTTPS_SERVER, "https://evil.example:8444/"));
        expect(false, MicBridge.isTrustedRequestOrigin(null, HTTPS_ORIGIN));
        expect(false, MicBridge.isTrustedRequestOrigin(HTTPS_SERVER, null));

        expect(true, MicBridge.isSameOriginIgnoringFragment(HTTPS_SERVER, HTTPS_PAGE));
        expect(true, MicBridge.isSameOriginIgnoringFragment(HTTPS_SERVER, HTTPS_ORIGIN));
        expect(false, MicBridge.isSameOriginIgnoringFragment(HTTPS_SERVER, "https://evil.example:8444/#/chat"));
        expect(false, MicBridge.isSameOriginIgnoringFragment(HTTPS_SERVER, HTTPS_ORIGIN + "\n"));
        expect(false, MicBridge.isSameOriginIgnoringFragment(HTTPS_SERVER, HTTPS_ORIGIN + "\u007f"));

        expect(true, MicBridge.isTrustedMicOrigin(HTTPS_SERVER, HTTPS_ORIGIN, HTTPS_PAGE, true));
        expect(false, MicBridge.isTrustedMicOrigin(HTTPS_SERVER, HTTPS_ORIGIN, HTTPS_PAGE, false));
        expect(true, MicBridge.isTrustedMicOrigin(CGNAT_SERVER, CGNAT_ORIGIN, CGNAT_PAGE, true));
        expect(false, MicBridge.isTrustedMicOrigin(CGNAT_SERVER, CGNAT_ORIGIN, CGNAT_PAGE, false));
    }

    private static void testPermissionDecisions() {
        String[] audioOnly = MicBridge.audioOnlyGrantResources();
        expect(1, audioOnly.length);
        expect(MicBridge.RESOURCE_AUDIO_CAPTURE, audioOnly[0]);

        String[] audioAndVideo = new String[]{MicBridge.RESOURCE_AUDIO_CAPTURE, VIDEO_RESOURCE};
        String[] videoOnly = new String[]{VIDEO_RESOURCE};

        expect(MicBridge.PermissionDecision.GRANT_AUDIO, MicBridge.decidePermission(
                HTTPS_SERVER, HTTPS_ORIGIN, HTTPS_PAGE, true, audioOnly, true));
        expect(MicBridge.PermissionDecision.REQUEST_RUNTIME_PERMISSION, MicBridge.decidePermission(
                HTTPS_SERVER, HTTPS_ORIGIN, HTTPS_PAGE, true, audioOnly, false));
        expect(MicBridge.PermissionDecision.GRANT_AUDIO, MicBridge.decidePermission(
                HTTPS_SERVER, HTTPS_ORIGIN, HTTPS_PAGE, true, audioAndVideo, true));
        expect(MicBridge.PermissionDecision.DENY, MicBridge.decidePermission(
                HTTPS_SERVER, HTTPS_ORIGIN, HTTPS_PAGE, true, videoOnly, true));
        expect(MicBridge.PermissionDecision.DENY, MicBridge.decidePermission(
                HTTPS_SERVER, HTTPS_ORIGIN, HTTPS_PAGE, true, new String[0], true));
        expect(MicBridge.PermissionDecision.DENY, MicBridge.decidePermission(
                HTTPS_SERVER, HTTPS_ORIGIN, HTTPS_PAGE, true, null, true));
        expect(MicBridge.PermissionDecision.DENY, MicBridge.decidePermission(
                HTTPS_SERVER, "https://other.example/", HTTPS_PAGE, true, audioOnly, true));
        expect(MicBridge.PermissionDecision.DENY, MicBridge.decidePermission(
                CGNAT_SERVER, CGNAT_ORIGIN, CGNAT_PAGE, false, audioOnly, true));
    }

    private static void testRecordAudioGrantResult() {
        expect(true, MicBridge.isRecordAudioGrantResult(
                new String[]{MicBridge.PERMISSION_RECORD_AUDIO}, new int[]{GRANTED}, GRANTED));
        expect(false, MicBridge.isRecordAudioGrantResult(
                new String[]{MicBridge.PERMISSION_RECORD_AUDIO}, new int[]{DENIED}, GRANTED));
        expect(false, MicBridge.isRecordAudioGrantResult(
                new String[]{"android.permission.CAMERA"}, new int[]{GRANTED}, GRANTED));
        expect(false, MicBridge.isRecordAudioGrantResult(
                new String[]{MicBridge.PERMISSION_RECORD_AUDIO}, new int[0], GRANTED));
        expect(false, MicBridge.isRecordAudioGrantResult(null, new int[]{GRANTED}, GRANTED));
        expect(false, MicBridge.isRecordAudioGrantResult(
                new String[]{MicBridge.PERMISSION_RECORD_AUDIO}, null, GRANTED));
    }

    private static void testLanguageTagSanitization() {
        expect("en", MicBridge.sanitizeLanguageTag("en"));
        expect("en-US", MicBridge.sanitizeLanguageTag(" en-US "));
        expect("zh-Hans-CN", MicBridge.sanitizeLanguageTag("zh-Hans-CN"));
        expect("es-419", MicBridge.sanitizeLanguageTag("es-419"));
        expect(null, MicBridge.sanitizeLanguageTag(null));
        expect(null, MicBridge.sanitizeLanguageTag(""));
        expect(null, MicBridge.sanitizeLanguageTag("   "));
        expect(null, MicBridge.sanitizeLanguageTag("-en"));
        expect(null, MicBridge.sanitizeLanguageTag("en-"));
        expect(null, MicBridge.sanitizeLanguageTag("en--US"));
        expect(null, MicBridge.sanitizeLanguageTag("en_US"));
        expect(null, MicBridge.sanitizeLanguageTag("en-US;drop"));
        String tooLong = repeat('a', MicBridge.MAX_LANGUAGE_TAG_LENGTH + 1);
        expect(null, MicBridge.sanitizeLanguageTag(tooLong));
        String maxValid = repeat('a', MicBridge.MAX_LANGUAGE_TAG_LENGTH);
        expect(maxValid, MicBridge.sanitizeLanguageTag(maxValid));
    }

    private static void testTranscriptBounds() {
        expect("", MicBridge.boundTranscript(null));
        expect("hello", MicBridge.boundTranscript("hello"));
        String exact = repeat('x', MicBridge.MAX_TRANSCRIPT_LENGTH);
        expect(exact, MicBridge.boundTranscript(exact));
        String over = repeat('x', MicBridge.MAX_TRANSCRIPT_LENGTH + 10);
        expect(MicBridge.MAX_TRANSCRIPT_LENGTH, MicBridge.boundTranscript(over).length());
        String surrogateBoundary = repeat('a', MicBridge.MAX_TRANSCRIPT_LENGTH - 1) + "\uD83D\uDE00";
        String bounded = MicBridge.boundTranscript(surrogateBoundary);
        expect(MicBridge.MAX_TRANSCRIPT_LENGTH - 1, bounded.length());
        expect(false, Character.isHighSurrogate(bounded.charAt(bounded.length() - 1)));
    }

    private static void testPayloadsAndDispatchScript() {
        expect("{\"ok\":true,\"text\":\"hello world\",\"error\":null}",
                MicBridge.formatActivityResultPayload(
                        MicBridge.ACTIVITY_RESULT_OK, Arrays.asList("   ", "hello world")));
        expect("{\"ok\":false,\"text\":\"\",\"error\":\"no_match\"}",
                MicBridge.formatActivityResultPayload(
                        MicBridge.ACTIVITY_RESULT_OK, Collections.singletonList("   ")));
        expect("{\"ok\":false,\"text\":\"\",\"error\":\"cancelled\"}",
                MicBridge.formatActivityResultPayload(MicBridge.ACTIVITY_RESULT_CANCELED, null));
        expect(1, MicBridge.RECOGNIZER_RESULT_NO_MATCH);
        expect(2, MicBridge.RECOGNIZER_RESULT_CLIENT_ERROR);
        expect(3, MicBridge.RECOGNIZER_RESULT_SERVER_ERROR);
        expect(4, MicBridge.RECOGNIZER_RESULT_NETWORK_ERROR);
        expect(5, MicBridge.RECOGNIZER_RESULT_AUDIO_ERROR);
        expect("{\"ok\":false,\"text\":\"\",\"error\":\"no_match\"}",
                MicBridge.formatActivityResultPayload(1, null));
        expect("{\"ok\":false,\"text\":\"\",\"error\":\"client_error\"}",
                MicBridge.formatActivityResultPayload(2, null));
        expect("{\"ok\":false,\"text\":\"\",\"error\":\"server_error\"}",
                MicBridge.formatActivityResultPayload(3, null));
        expect("{\"ok\":false,\"text\":\"\",\"error\":\"network_error\"}",
                MicBridge.formatActivityResultPayload(4, null));
        expect("{\"ok\":false,\"text\":\"\",\"error\":\"audio_error\"}",
                MicBridge.formatActivityResultPayload(5, null));
        expect("{\"ok\":false,\"text\":\"\",\"error\":\"client_error\"}",
                MicBridge.formatErrorPayload("   "));

        String payload = MicBridge.formatSuccessPayload("status check");
        String script = MicBridge.buildDispatchScript(HTTPS_SERVER, payload);
        expect(true, script != null);
        expect(true, script.contains("location.origin !== new URL(entry).origin"));
        expect(true, script.contains(MicBridge.CALLBACK_GLOBAL));
        expect(true, script.contains(MicBridge.EVENT_VOICE_RESULT));
        expect(null, MicBridge.buildDispatchScript("http://evil.example:8444", payload));
        expect(null, MicBridge.buildDispatchScript(HTTPS_SERVER, ""));
        expect(null, MicBridge.buildDispatchScript(HTTPS_SERVER, null));
    }

    private static void testJsonEscaping() {
        expect("null", MicBridge.escapeJsonString(null));
        expect("\"a\\\"b\\\\c\\n\\r\\t\"", MicBridge.escapeJsonString("a\"b\\c\n\r\t"));
        expect("\"\\u003c/script\\u003e\\u0026\"", MicBridge.escapeJsonString("</script>&"));
        expect("\"\\u2028\\u2029\"", MicBridge.escapeJsonString("\u2028\u2029"));
        expect("\"\\u0000\\u007f\"", MicBridge.escapeJsonString("\u0000\u007f"));
        expect("\"\\ud800\"", MicBridge.escapeJsonString("\uD800"));
        expect("\"\\udc00\"", MicBridge.escapeJsonString("\uDC00"));
        expect("\"\uD83D\uDE00\"", MicBridge.escapeJsonString("\uD83D\uDE00"));
    }

    private static String repeat(char ch, int count) {
        char[] buf = new char[count];
        Arrays.fill(buf, ch);
        return new String(buf);
    }

    private static void expect(Object expected, Object actual) {
        if (!Objects.equals(expected, actual)) {
            throw new AssertionError("Expected " + expected + ", got " + actual);
        }
    }
}

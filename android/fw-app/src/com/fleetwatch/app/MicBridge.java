package com.fleetwatch.app;

import java.net.URI;
import java.util.List;
import java.util.Locale;

/**
 * Pure-Java origin gating, microphone permission decisions, and strictly escaped
 * JSON/JS payload formatting for voice input. Zero android.* dependencies so all
 * logic runs directly in desktop JVM unit tests.
 */
final class MicBridge {
    static final String PERMISSION_RECORD_AUDIO = "android.permission.RECORD_AUDIO";
    static final String RESOURCE_AUDIO_CAPTURE = "android.webkit.resource.AUDIO_CAPTURE";

    static final int REQUEST_AUDIO_PERMISSION = 4003;
    static final int REQUEST_VOICE_RECOGNITION = 4004;
    static final int VOICE_MAX_RESULTS = 1;
    static final int MAX_LANGUAGE_TAG_LENGTH = 35;
    static final int MAX_TRANSCRIPT_LENGTH = 16_384;

    static final int ACTIVITY_RESULT_OK = -1;
    static final int ACTIVITY_RESULT_CANCELED = 0;
    static final int RECOGNIZER_RESULT_NO_MATCH = 1;
    static final int RECOGNIZER_RESULT_CLIENT_ERROR = 2;
    static final int RECOGNIZER_RESULT_SERVER_ERROR = 3;
    static final int RECOGNIZER_RESULT_NETWORK_ERROR = 4;
    static final int RECOGNIZER_RESULT_AUDIO_ERROR = 5;

    static final String EVENT_VOICE_RESULT = "fleetwatchvoiceresult";
    static final String CALLBACK_GLOBAL = "__fleetWatchVoiceResult";

    static final String ERROR_UNAVAILABLE = "unavailable";
    static final String ERROR_CANCELLED = "cancelled";
    static final String ERROR_NO_MATCH = "no_match";
    static final String ERROR_AUDIO = "audio_error";
    static final String ERROR_NETWORK = "network_error";
    static final String ERROR_SERVER = "server_error";
    static final String ERROR_CLIENT = "client_error";
    static final String ERROR_LAUNCH_FAILED = "launch_failed";

    private static final int JSON_CONTROL_LIMIT = 0x20;
    private static final int ASCII_DEL = 0x7F;
    private static final int JSON_QUOTE_OVERHEAD = 8;

    enum PermissionDecision {
        DENY,
        REQUEST_RUNTIME_PERMISSION,
        GRANT_AUDIO
    }

    private MicBridge() {}

    static boolean isTrustedRequestOrigin(String serverUrl, String requestOrigin) {
        if (serverUrl == null || requestOrigin == null || !requestOrigin.equals(requestOrigin.trim())) {
            return false;
        }
        if (!ApkUpdateVerifier.isSameOrigin(serverUrl, requestOrigin)) {
            return false;
        }
        URI uri = URI.create(requestOrigin);
        String path = uri.getRawPath();
        return uri.getRawQuery() == null && (path == null || path.isEmpty() || "/".equals(path));
    }

    static boolean isSameOriginIgnoringFragment(String serverUrl, String candidateUrl) {
        if (serverUrl == null || candidateUrl == null || !candidateUrl.equals(candidateUrl.trim())) {
            return false;
        }
        for (int i = 0; i < candidateUrl.length(); i++) {
            char c = candidateUrl.charAt(i);
            if (c <= JSON_CONTROL_LIMIT || c == ASCII_DEL) {
                return false;
            }
        }
        int hash = candidateUrl.indexOf('#');
        String withoutFragment = hash < 0 ? candidateUrl : candidateUrl.substring(0, hash);
        return ApkUpdateVerifier.isSameOrigin(serverUrl, withoutFragment);
    }

    static boolean isTrustedMicOrigin(
            String serverUrl, String requestOrigin, String currentPageUrl, boolean transportAllowed) {
        return transportAllowed
                && isTrustedRequestOrigin(serverUrl, requestOrigin)
                && isSameOriginIgnoringFragment(serverUrl, currentPageUrl);
    }

    static boolean requestsAudioCapture(String[] requestedResources) {
        if (requestedResources == null || requestedResources.length == 0) {
            return false;
        }
        for (String resource : requestedResources) {
            if (RESOURCE_AUDIO_CAPTURE.equals(resource)) {
                return true;
            }
        }
        return false;
    }

    static String[] audioOnlyGrantResources() {
        return new String[]{RESOURCE_AUDIO_CAPTURE};
    }

    static PermissionDecision decidePermission(
            String serverUrl,
            String requestOrigin,
            String currentPageUrl,
            boolean transportAllowed,
            String[] requestedResources,
            boolean hasRecordAudioPermission) {
        if (!isTrustedMicOrigin(serverUrl, requestOrigin, currentPageUrl, transportAllowed)) {
            return PermissionDecision.DENY;
        }
        if (!requestsAudioCapture(requestedResources)) {
            return PermissionDecision.DENY;
        }
        return hasRecordAudioPermission
                ? PermissionDecision.GRANT_AUDIO
                : PermissionDecision.REQUEST_RUNTIME_PERMISSION;
    }

    static boolean isRecordAudioGrantResult(String[] permissions, int[] grantResults, int grantedCode) {
        if (permissions == null || grantResults == null) {
            return false;
        }
        int len = Math.min(permissions.length, grantResults.length);
        for (int i = 0; i < len; i++) {
            if (PERMISSION_RECORD_AUDIO.equals(permissions[i]) && grantResults[i] == grantedCode) {
                return true;
            }
        }
        return false;
    }

    static String sanitizeLanguageTag(String raw) {
        if (raw == null) {
            return null;
        }
        String trimmed = raw.trim();
        if (trimmed.isEmpty() || trimmed.length() > MAX_LANGUAGE_TAG_LENGTH) {
            return null;
        }
        boolean previousHyphen = true;
        for (int i = 0; i < trimmed.length(); i++) {
            char c = trimmed.charAt(i);
            boolean alphaNum = (c >= 'a' && c <= 'z')
                    || (c >= 'A' && c <= 'Z')
                    || (c >= '0' && c <= '9');
            if (alphaNum) {
                previousHyphen = false;
            } else if (c == '-' && !previousHyphen && i < trimmed.length() - 1) {
                previousHyphen = true;
            } else {
                return null;
            }
        }
        return trimmed;
    }

    static String boundTranscript(String raw) {
        if (raw == null) {
            return "";
        }
        if (raw.length() <= MAX_TRANSCRIPT_LENGTH) {
            return raw;
        }
        int end = MAX_TRANSCRIPT_LENGTH;
        if (Character.isHighSurrogate(raw.charAt(end - 1))) {
            end--;
        }
        return raw.substring(0, end);
    }

    static String formatSuccessPayload(String transcript) {
        return "{\"ok\":true,\"text\":" + escapeJsonString(boundTranscript(transcript)) + ",\"error\":null}";
    }

    static String formatErrorPayload(String errorCode) {
        String normalized = (errorCode == null || errorCode.trim().isEmpty())
                ? ERROR_CLIENT
                : errorCode.trim();
        return "{\"ok\":false,\"text\":\"\",\"error\":" + escapeJsonString(normalized) + "}";
    }

    static String formatActivityResultPayload(int resultCode, List<String> matches) {
        if (resultCode == ACTIVITY_RESULT_OK) {
            if (matches != null) {
                for (String match : matches) {
                    if (match != null && !match.trim().isEmpty()) {
                        return formatSuccessPayload(match);
                    }
                }
            }
            return formatErrorPayload(ERROR_NO_MATCH);
        }
        if (resultCode == ACTIVITY_RESULT_CANCELED) {
            return formatErrorPayload(ERROR_CANCELLED);
        }
        if (resultCode == RECOGNIZER_RESULT_NO_MATCH) {
            return formatErrorPayload(ERROR_NO_MATCH);
        }
        if (resultCode == RECOGNIZER_RESULT_AUDIO_ERROR) {
            return formatErrorPayload(ERROR_AUDIO);
        }
        if (resultCode == RECOGNIZER_RESULT_NETWORK_ERROR) {
            return formatErrorPayload(ERROR_NETWORK);
        }
        if (resultCode == RECOGNIZER_RESULT_SERVER_ERROR) {
            return formatErrorPayload(ERROR_SERVER);
        }
        return formatErrorPayload(ERROR_CLIENT);
    }

    static String buildDispatchScript(String serverUrl, String jsonPayload) {
        String entry = BubblePage.entryUrl(serverUrl);
        if (entry == null || jsonPayload == null || jsonPayload.isEmpty()) {
            return null;
        }
        return String.join("\n",
                "((entry, raw) => {",
                "  if (location.origin !== new URL(entry).origin) return;",
                "  const payload = JSON.parse(raw);",
                "  if (typeof window." + CALLBACK_GLOBAL + " === 'function') {",
                "    try { window." + CALLBACK_GLOBAL + "(payload); } catch (_) {}",
                "  }",
                "  window.dispatchEvent(new CustomEvent('" + EVENT_VOICE_RESULT
                        + "', { detail: payload }));",
                "})(" + escapeJsonString(entry) + ", " + escapeJsonString(jsonPayload) + ");");
    }

    static String escapeJsonString(String value) {
        if (value == null) {
            return "null";
        }
        StringBuilder sb = new StringBuilder(value.length() + JSON_QUOTE_OVERHEAD);
        sb.append('"');
        int len = value.length();
        for (int i = 0; i < len; i++) {
            char c = value.charAt(i);
            switch (c) {
                case '"':
                    sb.append("\\\"");
                    break;
                case '\\':
                    sb.append("\\\\");
                    break;
                case '\b':
                    sb.append("\\b");
                    break;
                case '\f':
                    sb.append("\\f");
                    break;
                case '\n':
                    sb.append("\\n");
                    break;
                case '\r':
                    sb.append("\\r");
                    break;
                case '\t':
                    sb.append("\\t");
                    break;
                case '<':
                    sb.append("\\u003c");
                    break;
                case '>':
                    sb.append("\\u003e");
                    break;
                case '&':
                    sb.append("\\u0026");
                    break;
                case '\u2028':
                    sb.append("\\u2028");
                    break;
                case '\u2029':
                    sb.append("\\u2029");
                    break;
                default:
                    if (c < JSON_CONTROL_LIMIT || c == ASCII_DEL) {
                        appendUnicodeEscape(sb, c);
                    } else if (Character.isHighSurrogate(c)) {
                        if (i + 1 < len && Character.isLowSurrogate(value.charAt(i + 1))) {
                            sb.append(c);
                            sb.append(value.charAt(++i));
                        } else {
                            appendUnicodeEscape(sb, c);
                        }
                    } else if (Character.isLowSurrogate(c)) {
                        appendUnicodeEscape(sb, c);
                    } else {
                        sb.append(c);
                    }
                    break;
            }
        }
        sb.append('"');
        return sb.toString();
    }

    private static void appendUnicodeEscape(StringBuilder sb, char c) {
        sb.append(String.format(Locale.ROOT, "\\u%04x", (int) c));
    }
}

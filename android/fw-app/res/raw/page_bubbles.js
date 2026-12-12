// Invoked by the Android wrapper in the top-level Fleet Watch document.
(function (entry, pageId, title, threadId, replies) {
    if (window !== window.top || location.origin !== new URL(entry).origin) return;
    const tabSelector = ".bottom-nav button.bottom-tab";
    const keyOf = button => button.dataset.tab || button.textContent.trim();

    if (pageId) {
        // A freshly mounted React view may populate the navigation after onPageFinished.
        const select = () => {
            if (threadId) {
                if (pageId !== "chats" || typeof window.switchTab !== "function"
                        || typeof window.__fwLoadChatThread !== "function") return false;
                if (!window.__fwIsValidThreadLinkId?.(threadId)) return false;
                window.switchTab("chats");
                window.__fwLoadChatThread(threadId, replies);
                return true;
            }
            const tab = Array.from(document.querySelectorAll(tabSelector))
                .find(button => keyOf(button) === pageId || keyOf(button) === title);
            if (!tab) return false;
            tab.click();
            return true;
        };
        if (select()) return;
        const observer = new MutationObserver(() => {
            if (select()) observer.disconnect();
        });
        observer.observe(document.documentElement, { childList: true, subtree: true });
        const renderTimeoutMs = 10000;
        setTimeout(() => observer.disconnect(), renderTimeoutMs);
        return;
    }

    if (window.FleetWatchAndroid) return;
    const bridge = {
        canUseMessageBubbles() {
            return window.prompt("FleetWatchPhone.canUseMessageBubbles", "") === "true";
        },
        notifyMessageBubble(payloadJson) {
            return typeof payloadJson === "string" &&
                window.prompt("FleetWatchPhone.notifyMessageBubble", payloadJson) === "true";
        },
        getMessageBubblesEnabled() { return window.FleetWatchPhone?.getMessageBubblesEnabled() === true; },
        setMessageBubblesEnabled(enabled) { window.FleetWatchPhone?.setMessageBubblesEnabled(enabled); },
        testMessageBubble() { return window.FleetWatchPhone?.testMessageBubble() === true; },
        floatAsBubble() { return window.FleetWatchPhone?.floatAsBubble() === true; },
        canUseBubbles() {
            return window.prompt("FleetWatchAndroid.canUseBubbles", "") === "true";
        },
        openPageBubble(pageId, title) {
            // Native resolves the notification label from the same allowlist as the page ID.
            return typeof pageId === "string" &&
                window.prompt("FleetWatchAndroid.openPageBubble", pageId) === "true";
        }
    };
    window.FleetWatchAndroid = bridge;
    window.dispatchEvent(new Event("fleetwatchandroidready"));
    document.addEventListener("click", event => {
        const tab = event.target.closest?.(tabSelector);
        // Android can suppress even an accepted notification. Keep the original tab click in all cases.
        if (event.isTrusted && tab) bridge.openPageBubble(keyOf(tab), tab.textContent.trim());
    }, true);
})

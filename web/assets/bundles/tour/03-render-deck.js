  // ---- page 6: tutorial ----
  function renderDeck(body, cards) {
    const T = COPY.tutorial;
    const i = Math.max(0, Math.min(cards.length - 1, st.cardIdx));
    const show = (k, key) => { if (k < 0 || k >= cards.length) return; st.cardIdx = k; render(key); };
    const deck = el("div", "fwt-deck");
    deck.setAttribute("role", "region");
    deck.setAttribute("aria-roledescription", "carousel");
    deck.setAttribute("aria-label", T.deckLabel);
    const c = cards[i];
    const card = el("div", "fwt-card");
    card.setAttribute("aria-live", "polite");
    card.append(el("div", "fwt-card-num", i + 1), el("h3", "fwt-card-title", c.title), el("p", "fwt-card-text", c.text));
    let x0 = null;
    card.addEventListener("pointerdown", (e) => { x0 = e.clientX; });
    card.addEventListener("pointercancel", () => { x0 = null; });
    card.addEventListener("pointerup", (e) => {
      if (x0 === null) return;
      const dx = e.clientX - x0;
      x0 = null;
      if (Math.abs(dx) >= CFG.swipeMinPx) show(i + (dx < 0 ? 1 : -1));
    });
    const dots = el("div", "fwt-dots");
    cards.forEach((cc, k) => {
      const d = el("button", "fwt-dot");
      d.type = "button";
      d.setAttribute("data-fwt-k", "dot" + k);
      d.setAttribute("aria-label", fill(T.cardLabel, { n: k + 1, total: cards.length, title: cc.title }));
      if (k === i) d.setAttribute("aria-current", "step");
      d.addEventListener("click", () => show(k, "dot" + k));
      dots.appendChild(d);
    });
    const nav = el("div", "fwt-deck-nav");
    const prev = btn("‹ " + T.prevCard, null, () => show(i - 1, "prevCard"), { "data-fwt-k": "prevCard" });
    const nx = btn(T.nextCard + " ›", null, () => show(i + 1, "nextCard"), { "data-fwt-k": "nextCard" });
    prev.disabled = i === 0;
    nx.disabled = i === cards.length - 1;
    nav.append(prev, nx);
    deck.addEventListener("keydown", (e) => {
      if (e.key === "ArrowRight") { e.preventDefault(); show(i + 1, "nextCard"); }
      else if (e.key === "ArrowLeft") { e.preventDefault(); show(i - 1, "prevCard"); }
    });
    deck.append(card, dots, nav);
    body.appendChild(deck);
  }

  function renderCoder(body) {
    const T = COPY.tutorial.engineer;
    const s1 = section(T.conceptsTitle);
    s1.appendChild(terms(T.concepts));
    const s2 = section(T.basicsTitle);
    const ol = el("ol", "fwt-list");
    T.basics.forEach((b) => ol.appendChild(el("li", null, b)));
    s2.appendChild(ol);
    body.append(s1, s2);
  }

  function expertPages() {
    const out = [];
    COPY.tutorial.complex.sections.forEach((s, si) => {
      const parts = Math.ceil(s.items.length / CFG.expertPageSize);
      for (let p = 0; p < parts; p++) {
        out.push({ si, part: p + 1, parts, items: s.items.slice(p * CFG.expertPageSize, (p + 1) * CFG.expertPageSize) });
      }
    });
    return out;
  }

  function renderExpert(body) {
    const T = COPY.tutorial.complex;
    const pages = expertPages();
    const i = Math.max(0, Math.min(pages.length - 1, st.expertPage));
    const pg = pages[i];
    const goPage = (k, key) => { if (k < 0 || k >= pages.length) return; st.expertPage = k; render(key); };
    const idx = el("nav", "fwt-index");
    idx.setAttribute("aria-label", T.indexLabel);
    T.sections.forEach((s, si) => {
      const b = btn(s.title, null, () => goPage(pages.findIndex((p) => p.si === si), "sec" + si), { "data-fwt-k": "sec" + si });
      if (si === pg.si) b.setAttribute("aria-current", "true");
      idx.appendChild(b);
    });
    const title = T.sections[pg.si].title;
    const sec = section(pg.parts > 1 ? fill(T.partLabel, { title, n: pg.part, total: pg.parts }) : title);
    sec.appendChild(terms(pg.items));
    const pager = el("div", "fwt-pager");
    const prev = btn(T.prevPage, null, () => goPage(i - 1, "prevPage"), { "data-fwt-k": "prevPage" });
    const nx = btn(T.nextPage, null, () => goPage(i + 1, "nextPage"), { "data-fwt-k": "nextPage" });
    prev.disabled = i === 0;
    nx.disabled = i === pages.length - 1;
    pager.append(prev, el("span", "fwt-pager-label", fill(T.pageLabel, { n: i + 1, total: pages.length })), nx);
    body.append(idx, sec, pager);
  }

  function renderTutorial(body) {
    if (CFG.autoCheckRoles.includes(st.mode) && st.safe.status !== "idle") {
      const s = msgEl("");
      s.setAttribute("data-fwt-safe", "");
      s.setAttribute("data-fwt-safe-prefix", "");
      s.setAttribute("aria-live", "polite");
      body.appendChild(s);
      paintSafe();
    }
    if (st.mode === "engineer") renderCoder(body);
    else if (st.mode === "complex") renderExpert(body);
    else renderDeck(body, COPY.tutorial[st.mode] || COPY.tutorial.default);
  }

  const RENDER = { role: renderRole, about: renderAbout, setup: renderSetup, settings: renderSettings, check: renderCheck, tutorial: renderTutorial };

  window.fwTour = Object.freeze({ CFG, COPY, open, close: closeDlg, enabled, isOpen: () => !!(dlg && dlg.open), expertPageCount: () => expertPages().length });
})();

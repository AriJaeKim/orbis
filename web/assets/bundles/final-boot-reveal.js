
(function () {
  function done() {
    if (typeof window.__fwFinishBoot === "function") {
      window.__fwFinishBoot();
    } else {
      document.documentElement.classList.remove("fw-booting");
    }
  }
  function scheduleDone() {
    if (typeof window.requestAnimationFrame === "function") {
      window.requestAnimationFrame(function () {
        window.requestAnimationFrame(done);
      });
    } else {
      done();
    }
  }
  if (document.readyState === "loading") {
    document.addEventListener("DOMContentLoaded", scheduleDone, { once: true });
  } else {
    scheduleDone();
  }
})();


(() => {
  const SPEED_KEY = "fw.motionSpeed.v1", FIT_KEY = "fw.wallpaperFit.v1";
  const DEFAULT_SPEED = 100;
  const speed = document.getElementById("studioSpeed"), fit = document.getElementById("studioFit");
  const root = document.documentElement.style;
  try {
    speed.value = localStorage.getItem(SPEED_KEY) || DEFAULT_SPEED;
    fit.value = localStorage.getItem(FIT_KEY) || "cover";
  } catch (_) { speed.value = DEFAULT_SPEED; }
  function paint() {
    root.setProperty("--studio-fit", fit.value || "cover");
    root.setProperty("--studio-speed", String(speed.valueAsNumber / DEFAULT_SPEED));
    speed.nextElementSibling.textContent = speed.value + "%";
  }
  speed.oninput = fit.onchange = () => {
    paint();
    try {
      localStorage.setItem(SPEED_KEY, speed.value);
      localStorage.setItem(FIT_KEY, fit.value);
    } catch (_) {}
  };
  paint();
})();

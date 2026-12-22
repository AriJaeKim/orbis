"use strict";
// The generated list the dashboard loads, for tests that run parts of index.html on their own.
const fs = require("node:fs");
const path = require("node:path");
const vm = require("node:vm");

const page = { window: {} };
vm.runInNewContext(fs.readFileSync(path.join(__dirname, "../web/assets/generated/pacing-modes.js"), "utf8"), page);
exports.ORBIS_PACING_MODES = page.window.ORBIS_PACING_MODES;

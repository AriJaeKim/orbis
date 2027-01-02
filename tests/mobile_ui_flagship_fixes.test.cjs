"use strict";
const { test } = require("node:test");
const assert = require("node:assert/strict");
const { readFileSync, readdirSync } = require("node:fs");
const { join } = require("node:path");
const vm = require("node:vm");

const ROOT = join(__dirname, "..");
const read = rel => readFileSync(join(ROOT, rel), "utf8");

test("remote delegate rows prefer remote target host over parent host with local fallback", () => {
  const badge = { hidden: true, textContent: "", title: "" };
  const window = { __fwAllThreads: [], __fwAllDelegates: [] };
  const document = {
    getElementById: id => (id === "orchHost" ? badge : null),
    createElement: tag => ({ tag }),
  };
  vm.runInNewContext(read("web/assets/host_labels.js"), { window, document });
  const host = window.fwHost;

  host.learn([
    { id: "sub-remote", host_name: "DESKTOP-5PR6M9A", remote_host: "DESKTOP-5PR6M9A" },
    { id: "main-console", host_name: "Ariels-PC" },
  ]);

  // Remote delegate with parent host_name still resolves to remote target host.
  assert.equal(
    host.name({
      id: "t3del_1",
      title: "AGY Burn (5PR): SEC-01 & SEC-02",
      host_name: "Ariels-PC",
      remoteChild: { label: "DESKTOP-5PR6M9A", environmentId: "env-5pr" },
    }),
    "DESKTOP-5PR6M9A",
  );
  assert.equal(
    host.name({
      id: "t3del_2",
      host_name: "Ariels-PC",
      remote_host: "DESKTOP-5PR6M9A.tail.ts.net",
    }),
    "DESKTOP-5PR6M9A",
  );
  assert.equal(
    host.name({
      id: "t3del_3",
      host_name: "Ariels-PC",
      remote_environment_id: "env-5pr-only",
    }),
    "env-5pr-only",
  );
  // Local delegates fall back to the parent/local host.
  assert.equal(host.name({ id: "t3del_local", target_node: "local" }), "Ariels-PC");
  assert.equal(host.name({ id: "t3del_plain" }), "Ariels-PC");

  // buildDelegateItem forwards remote host metadata from subagents into delegate rows.
  const orchPageJs = read("web/assets/bundles/console-polish/02-orch-page.js");
  const start = orchPageJs.indexOf("function buildDelegateItem(");
  const end = orchPageJs.indexOf("function collectRunningIdSet(", start);
  const buildBlock = orchPageJs.slice(start, end);
  assert.match(buildBlock, /remote_host:\s*d\.remote_host/);
  assert.match(buildBlock, /remote_environment_id:\s*d\.remote_environment_id/);
  assert.match(buildBlock, /remoteChild:\s*d\.remoteChild\s*\|\|\s*d\.remote_child/);
});

test("mobile composer keeps 2-row flex layout, >=40px targets, and visible Send on 360px-430px", () => {
  const dash25 = read("web/assets/bundles/dashboard/25.css");
  const cardMatch = dash25.match(/\.orch-compose-card\s*\{[^}]*\}/);
  assert.ok(cardMatch, "dashboard/25.css should contain .orch-compose-card");
  assert.doesNotMatch(
    cardMatch[0],
    /flex-direction:\s*column/,
    "dashboard/25.css must not stack .orch-compose-card vertically into a column",
  );

  const mobileCss = read("web/assets/bundles/mobile-composer.css");
  assert.match(
    mobileCss,
    /#orchPage\s+\.orch-compose-card[\s\S]*?flex-direction:\s*row;[\s\S]*?flex-wrap:\s*wrap;/,
  );
  assert.match(
    mobileCss,
    /#orchPage\s+\.orch-compose-card\s+#orchDraft[\s\S]*?order:\s*-1;[\s\S]*?flex:\s*1\s+0\s+100%;/,
  );
  assert.match(mobileCss, /#orchToolsPillBtn\s*\{\s*margin-right:\s*auto;\s*\}/);
  assert.match(mobileCss, /#orchSend\s*\{[^}]*width:\s*42px\s*!important;[^}]*min-height:\s*42px\s*!important;/);
  assert.match(mobileCss, /#orchAttachBtn,[\s\S]*?#orchToolsPillBtn,[\s\S]*?#orchVoiceBtn\s*\{[^}]*min-width:\s*40px;[^}]*min-height:\s*40px;/);
  assert.match(mobileCss, /#orchTargetBtn\.orch-pill-target\s*\{[^}]*max-width:\s*clamp\(64px,\s*28vw,\s*108px\);/);

  // Budget check at 360px viewport: 360 - 20 outer pad - 22 card pad = 318px inner width.
  // 40 (+) + 40 (tools) + 101 (target @ 28vw) + 40 (mic) + 42 (send) + 4*6 (gaps) = 287px <= 318px.
  const inner360 = 360 - 20 - 22;
  const rowWidth360 = 40 + 40 + Math.round(360 * 0.28) + 40 + 42 + 4 * 6;
  assert.ok(rowWidth360 <= inner360, `Expected ${rowWidth360}px <= ${inner360}px at 360px viewport`);
});

test("floating scroll-to-bottom button clears right-hand Delegate labels and bottom stream rows", () => {
  const mobileCss = read("web/assets/bundles/mobile-composer.css");
  assert.match(mobileCss, /#orchPage\.is-docked-main\s+\.orch-stream\s*\{[^}]*padding-bottom:\s*60px;/);
  assert.match(
    mobileCss,
    /#orchPage\.is-docked-main\s+#fwMainConsoleLiveFeed\s+\.orch-feed-run\s*\{[^}]*flex-wrap:\s*wrap;[^}]*padding-right:\s*44px\s*!important;/,
  );
  assert.match(mobileCss, /#orchPage\s+#fwScrollBottomBtn\.fw-scroll-bottom-btn\s*\{[^}]*right:\s*10px;[^}]*bottom:\s*8px;[^}]*z-index:\s*20;/);
  assert.match(mobileCss, /#orchPage\s+#orchNew\.orch-new\s*\{[^}]*bottom:\s*58px;/);
});

test("mobile header stacks thread controls onto row 2 so title, host, and status stay unclipped", () => {
  const mainModelJs = read("web/assets/thread_main_model.js");
  assert.match(mainModelJs, /field\.className\s*=\s*"orch-thread-controls"/);

  const mobileCss = read("web/assets/bundles/mobile-composer.css");
  assert.match(mobileCss, /@media\s*\(max-width:\s*640px\)/);
  assert.match(mobileCss, /#orchPage\.is-docked-main\s+\.orch-top\s*\{[^}]*flex-wrap:\s*wrap;/);
  assert.match(mobileCss, /#orchPage\.is-docked-main\s+\.orch-top-left\s*\{[^}]*flex-wrap:\s*wrap;[^}]*width:\s*100%;/);
  assert.match(mobileCss, /#orchPage\.is-docked-main\s+\.orch-thread-controls\s*\{[^}]*flex:\s*1\s+0\s+100%;[^}]*width:\s*100%;/);
  assert.match(mobileCss, /#orchPage\.is-docked-main\s+\.orch-thread-controls\s*>\s*\.tool-select\s*\{[^}]*min-width:\s*0;[^}]*max-width:\s*100%;/);
});

test("no banned :has() CSS selectors exist in web styles or bundles", () => {
  for (const dir of ["web/assets/styles", "web/assets/bundles", "web/assets/bundles/dashboard"]) {
    for (const file of readdirSync(join(ROOT, dir))) {
      if (!file.endsWith(".css")) continue;
      const css = read(join(dir, file));
      assert.doesNotMatch(css, /:has\(/, `${dir}/${file} must not use banned :has() selector`);
    }
  }
});

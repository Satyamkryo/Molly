// Dev-only end-to-end driver for the mock stack (NOT shipped).
//
// Drives the real Molly window over the WebView2 DevTools protocol
// (the app is started with WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS=
// --remote-debugging-port=<port>) through one complete workflow:
//   home -> send message -> brief -> reference picture -> approve ->
//   Make it -> job card -> podium -> Export GLB
// and records how long each step takes, so "smooth" is measured.
//
// Usage:
//   node scripts/e2e-mock.mjs --cdp 9222 --exports <dir> --report <file>
//
// Exit code 0 when every step passed and the exported GLB exists.

import { existsSync, readdirSync, writeFileSync } from "node:fs";
import { join } from "node:path";

const args = process.argv.slice(2);
function arg(name, fallback) {
  const index = args.indexOf(`--${name}`);
  return index >= 0 && args[index + 1] ? args[index + 1] : fallback;
}
const CDP_PORT = Number(arg("cdp", "9222"));
const EXPORT_DIR = arg("exports", "");
const REPORT_PATH = arg("report", "");
const TIMEOUT_MS = Number(arg("timeout", "180000"));

const sleep = (ms) => new Promise((resolve) => setTimeout(resolve, ms));

async function findPageTarget() {
  const deadline = Date.now() + 90000;
  let lastError = "";
  while (Date.now() < deadline) {
    try {
      const response = await fetch(`http://127.0.0.1:${CDP_PORT}/json/list`);
      const targets = await response.json();
      const page = targets.find(
        (t) => t.type === "page" && typeof t.url === "string" && t.url.startsWith("http://localhost:1420"),
      );
      if (page?.webSocketDebuggerUrl) return page;
      lastError = `no page target yet (${targets.map((t) => `${t.type}:${t.url}`).join(", ")})`;
    } catch (error) {
      lastError = String(error);
    }
    await sleep(250);
  }
  throw new Error(`could not find the Molly page on CDP port ${CDP_PORT}: ${lastError}`);
}

class Cdp {
  constructor(ws) {
    this.ws = ws;
    this.nextId = 1;
    this.pending = new Map();
    this.exceptions = [];
    ws.addEventListener("message", (event) => {
      const message = JSON.parse(event.data);
      if (message.id && this.pending.has(message.id)) {
        const { resolve, reject } = this.pending.get(message.id);
        this.pending.delete(message.id);
        if (message.error) reject(new Error(message.error.message));
        else resolve(message.result);
        return;
      }
      if (message.method === "Runtime.exceptionThrown") {
        const details = message.params?.exceptionDetails;
        this.exceptions.push(details?.exception?.description ?? details?.text ?? "exception");
      }
    });
  }
  send(method, params = {}) {
    const id = this.nextId++;
    return new Promise((resolve, reject) => {
      this.pending.set(id, { resolve, reject });
      this.ws.send(JSON.stringify({ id, method, params }));
    });
  }
  async evaluate(expression) {
    const result = await this.send("Runtime.evaluate", {
      expression,
      awaitPromise: true,
      returnByValue: true,
    });
    if (result.exceptionDetails) {
      throw new Error(
        `page evaluate failed: ${result.exceptionDetails.exception?.description ?? result.exceptionDetails.text}`,
      );
    }
    return result.result?.value;
  }
}

async function main() {
  const target = await findPageTarget();
  const ws = new WebSocket(target.webSocketDebuggerUrl);
  await new Promise((resolve, reject) => {
    ws.addEventListener("open", resolve, { once: true });
    ws.addEventListener("error", (event) => reject(new Error(`CDP socket error: ${event.message ?? "unknown"}`)), {
      once: true,
    });
  });
  const cdp = new Cdp(ws);
  await cdp.send("Runtime.enable");
  await cdp.send("Page.enable");

  const report = { startedAt: new Date().toISOString(), timingsMs: {}, checks: {}, errors: [] };
  const t0 = Date.now();
  const mark = (name) => {
    report.timingsMs[name] = Date.now() - t0;
    process.stdout.write(`  ${name}: ${report.timingsMs[name]} ms\n`);
  };

  async function debugState() {
    try {
      return await cdp.evaluate(`JSON.stringify({
        url: location.href,
        composer: document.querySelector("#composer-field")?.value ?? null,
        buttons: [...document.querySelectorAll("button")].slice(0, 25).map((b) => ({
          cls: b.className,
          label: b.getAttribute("aria-label"),
          text: b.textContent.trim().slice(0, 30),
          disabled: b.disabled,
        })),
      })`);
    } catch (error) {
      return `(debug state unavailable: ${error.message})`;
    }
  }

  async function waitFor(description, expression, timeout = TIMEOUT_MS) {
    const deadline = Date.now() + timeout;
    while (Date.now() < deadline) {
      try {
        if (await cdp.evaluate(expression)) return true;
      } catch {
        // page still loading or mid-navigation
      }
      await sleep(50);
    }
    throw new Error(`timed out waiting for ${description}; page state: ${await debugState()}`);
  }

  const matchButton = (label, selector = null) => `(() => {
    const root = ${selector === null ? "document" : `document.querySelector(${JSON.stringify(selector)})`};
    if (!root) return null;
    const buttons = [
      ...(root.matches && root.matches("button") ? [root] : []),
      ...root.querySelectorAll("button"),
    ];
    const wanted = ${JSON.stringify(label)};
    return (
      buttons.find(
        (b) =>
          !b.disabled &&
          (b.textContent.trim().includes(wanted) || (b.getAttribute("aria-label") ?? "").includes(wanted)),
      ) ?? null
    );
  })()`;

  const clickButton = (label, selector = null) =>
    cdp.evaluate(`(() => {
      const match = ${matchButton(label, selector)};
      if (!match) return false;
      match.click();
      return true;
    })()`);

  async function clickWhenReady(description, label, selector = null) {
    await waitFor(description, `!!${matchButton(label, selector)}`);
    const clicked = await clickButton(label, selector);
    if (!clicked) throw new Error(`could not click "${label}"`);
  }

  // 1. Home composer is ready.
  await waitFor("home composer", `!!document.querySelector("#composer-field")`);
  mark("home_ready");

  // 2. Send a vague picture request; the bubble and chat appear at once.
  const prompt = "lets create an image";
  await cdp.evaluate(`(() => {
    const el = document.querySelector("#composer-field");
    const setter = Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, "value").set;
    setter.call(el, ${JSON.stringify(prompt)});
    el.dispatchEvent(new Event("input", { bubbles: true }));
  })()`);
  await clickWhenReady("enabled Send button", "Send", ".composer-actions");
  const tSend = Date.now();
  report.timingsMs.send_click_to_user_bubble = null;
  await waitFor("user message bubble", `!!document.querySelector(".user-message")`, 5000);
  report.timingsMs.send_click_to_user_bubble = Date.now() - tSend;
  mark("user_bubble");

  // 3. The reply streams; the composer unlocks when the words finish.
  await waitFor("assistant reply text", `(() => {
    const el = document.querySelector(".assistant-message");
    return !!el && el.textContent.trim().length > 10;
  })()`);
  mark("first_reply_text");
  // The words finish and Molly works in the background: the working
  // row shows, and the composer is free for the next message.
  await waitFor("background working row", `!!document.querySelector(".working-row")`);
  const tReplyDone = Date.now();
  mark("reply_done");
  const workingState = await cdp.evaluate(`({
    stop: !!document.querySelector(".conversation-composer .composer-stop"),
    send: !!document.querySelector(".conversation-composer .composer-send"),
  })`);
  report.checks.brief_pending_hint_shown = true;
  report.checks.composer_free_while_working = workingState.send && !workingState.stop;

  // 4. The reply must not send the user to the brief card; the
  //    suggested answers arrive on the background proposal event.
  const replyText = await cdp.evaluate(`document.querySelector(".assistant-message")?.textContent ?? ""`);
  report.checks.reply_mentions_brief_card = /brief card|Create a reference picture/i.test(replyText);
  await waitFor("question card (question 1 of 2)", `(() => {
    const card = document.querySelector(".question-card");
    const step = card && card.querySelector(".question-step");
    return (
      !!card &&
      !!step &&
      step.textContent.includes("Question 1 of 2") &&
      card.textContent.includes("A character") &&
      card.textContent.includes("Recommended")
    );
  })()`);
  report.checks.no_type_below_hint = await cdp.evaluate(
    `!(document.querySelector(".question-card")?.textContent ?? "").includes("Type your own answer below")`,
  );
  report.timingsMs.reply_done_to_question_card = Date.now() - tReplyDone;
  report.checks.question_card_title = await cdp.evaluate(
    `document.querySelector(".question-card-title")?.textContent ?? ""`,
  );
  report.checks.question_card_step = await cdp.evaluate(
    `document.querySelector(".question-step")?.textContent ?? ""`,
  );
  // The card has no input of its own: a typed answer goes through
  // the composer, whose placeholder says so while the card is shown.
  report.checks.composer_connected_to_card = await cdp.evaluate(
    `(document.querySelector("#composer-field")?.getAttribute("placeholder") ?? "").includes("Type your own answer")`,
  );
  // The card is docked to the composer, not sitting in the transcript.
  report.checks.question_card_docked_to_composer = await cdp.evaluate(
    `!!document.querySelector(".conversation-composer .question-card") &&
     !document.querySelector(".transcript .question-card")`,
  );
  mark("question_card_shown");
  // A screenshot of the card itself for the record.
  try {
    const qshot = await cdp.send("Page.captureScreenshot", { format: "png" });
    if (REPORT_PATH) {
      writeFileSync(
        REPORT_PATH.replace(/\.json$/i, ".question.png"),
        Buffer.from(qshot.data, "base64"),
      );
    }
  } catch {
    // Nice to have, never a failure.
  }

  // 5. Answer both questions on the one card. Question 1 is answered
  //    by typing in the composer: that enables Next, advances to
  //    question 2 (not sending yet) and clears the composer. Question
  //    2 is answered by picking an option and Send answers; the
  //    combined answer is sent and Molly starts the picture on it.
  const tChip = Date.now();
  report.checks.next_disabled_initially = await cdp.evaluate(
    `document.querySelector(".question-next")?.disabled === true`,
  );
  await cdp.evaluate(`(() => {
    const el = document.querySelector("#composer-field");
    const setter = Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, "value").set;
    setter.call(el, "A dragon");
    el.dispatchEvent(new Event("input", { bubbles: true }));
  })()`);
  await waitFor(
    "Next enabled after typing in the composer",
    `document.querySelector(".question-next")?.disabled === false`,
    3000,
  );
  report.checks.next_enabled_by_typed_answer = true;
  await clickWhenReady("Next button", "Next", ".question-card-footer");
  await waitFor("question 2 of 2", `(() => {
    const card = document.querySelector(".question-card");
    return (
      !!card &&
      (card.querySelector(".question-step")?.textContent ?? "").includes("Question 2 of 2") &&
      card.textContent.includes("Cute cartoon")
    );
  })()`, 5000);
  report.timingsMs.question_one_to_two = Date.now() - tChip;
  report.checks.composer_cleared_after_answer = await cdp.evaluate(
    `(document.querySelector("#composer-field")?.value ?? "") === ""`,
  );
  await clickWhenReady("Cute cartoon option", "Cute cartoon", ".question-options");
  await clickWhenReady("Send answers button", "Send answers", ".question-card-footer");
  await waitFor("answer sent as user message", `(() => {
    const bubbles = [...document.querySelectorAll(".user-message")];
    return (
      bubbles.length >= 2 &&
      bubbles[bubbles.length - 1].textContent.trim() ===
        "What are you picturing? → A dragon\\nWhat style are you picturing? → Cute cartoon"
    );
  })()`, 5000);
  report.timingsMs.chip_click_to_user_bubble = Date.now() - tChip;
  mark("answer_sent");
  await waitFor("picture card started by Molly", `!!document.querySelector(".reference-card")`, 15000);
  report.timingsMs.chip_click_to_picture_card = Date.now() - tChip;
  mark("picture_card_started");
  // The internal prompt curation is shown as a stage on the card
  // ("Thinking about your idea", "Curating the prompt", ...).
  let sawPromptStage = false;
  const stageDeadline = Date.now() + 2500;
  while (Date.now() < stageDeadline) {
    const stageText = await cdp.evaluate(
      `document.querySelector(".reference-card .reference-note")?.textContent ?? ""`,
    );
    if (/Thinking about your idea|Curating the prompt|Refining the prompt/.test(stageText)) {
      sawPromptStage = true;
      break;
    }
    await sleep(40);
  }
  report.checks.picture_prompt_stage_shown = sawPromptStage;
  // Cancel that picture: the card settles at once and nothing from
  // it appears later. Then ask for it again.
  const tCancel = Date.now();
  await clickWhenReady("Cancel picture", "Cancel picture", ".reference-card");
  const isCancelled = `(document.querySelector(".reference-card .reference-note")?.textContent ?? "").includes("Picture cancelled")`;
  await waitFor("picture cancelled", isCancelled, 5000);
  report.timingsMs.cancel_click_to_cancelled = Date.now() - tCancel;
  await sleep(3000);
  report.checks.cancelled_picture_stays_cancelled = await cdp.evaluate(
    `${isCancelled} && !document.querySelector(".reference-card img")`,
  );
  await clickWhenReady("Try again", "Try again", ".reference-card");
  mark("picture_cancelled_and_retried");
  await waitFor("reference picture ready", `(() => {
    const img = document.querySelector(".reference-card .reference-thumb img");
    return !!img && img.complete && img.naturalWidth > 0;
  })()`);
  mark("picture_ready");
  await waitFor("brief card with Make it", `(() => {
    const card = document.querySelector(".brief-card");
    return !!card && [...card.querySelectorAll("button")].some((b) => b.textContent.includes("Make it"));
  })()`);
  mark("brief_card");
  await clickWhenReady("Approve this picture", "Approve this picture", ".reference-card:has(img) .reference-actions");
  await waitFor("picture approved", `(() => {
    const actions = document.querySelector(".reference-card:has(img) .reference-actions");
    return !!actions && actions.textContent.includes("Approved picture");
  })()`);
  mark("picture_approved");

  // 6. Make it: the job card must appear immediately (the capability
  //    probe and Creator prompt run behind it now).
  const tMakeIt = Date.now();
  await clickWhenReady("Make it", "Make it", ".brief-actions");
  await waitFor("job card", `!!document.querySelector(".job-card")`, 10000);
  report.timingsMs.make_it_to_job_card = Date.now() - tMakeIt;
  mark("job_card");

  // 7. Generation finishes; the podium opens with the model.
  await waitFor(
    "finished job (View model or error banner)",
    `(() => {
      const card = document.querySelector(".job-card");
      if (!card) return false;
      if (card.querySelector(".connection-banner")) return true;
      return [...card.querySelectorAll("button")].some((b) => b.textContent.includes("View model"));
    })()`,
  );
  const jobError = await cdp.evaluate(`(() => {
    const banner = document.querySelector(".job-card .connection-banner");
    return banner ? banner.textContent : null;
  })()`);
  if (jobError) throw new Error(`generation failed in the job card: ${jobError}`);
  mark("model_ready");
  await waitFor("podium with asset name", `(() => {
    const name = document.querySelector(".podium-name");
    return !!name && name.textContent.trim().length > 0;
  })()`);
  await waitFor("viewer finished opening", `(() => {
    const titles = [...document.querySelectorAll(".podium-empty-title")];
    return !titles.some((t) => t.textContent.includes("Opening your model"));
  })()`);
  mark("podium_ready");

  // 8. Export the selected version; the confirmation names the file.
  await clickWhenReady("Export GLB", "Export GLB", ".podium-export-row");
  await waitFor("export confirmation", `(() => {
    const el = document.querySelector(".export-confirmation");
    return !!el && el.textContent.includes("Saved as");
  })()`);
  mark("exported");
  const exportedName = await cdp.evaluate(`document.querySelector(".export-confirmation strong")?.textContent ?? ""`);
  report.checks.exported_file = exportedName;
  if (EXPORT_DIR) {
    const present = existsSync(join(EXPORT_DIR, exportedName));
    report.checks.exported_file_exists = present;
    if (!present) {
      report.checks.exported_dir_listing = existsSync(EXPORT_DIR) ? readdirSync(EXPORT_DIR) : [];
    }
  }

  // 9. The sidebar shows a real chat name, not "New chat".
  const sidebarTitle = await cdp.evaluate(
    `document.querySelector(".chat-row.active .chat-row-title")?.textContent ?? ""`,
  );
  report.checks.sidebar_title = sidebarTitle;
  report.checks.sidebar_title_named = sidebarTitle.length > 0 && sidebarTitle !== "New chat";

  // A screenshot for the record, next to the report when asked.
  try {
    const shot = await cdp.send("Page.captureScreenshot", { format: "png" });
    if (REPORT_PATH) {
      writeFileSync(REPORT_PATH.replace(/\.json$/i, ".png"), Buffer.from(shot.data, "base64"));
    }
  } catch {
    // A screenshot is nice to have, never a failure.
  }

  // 10. Delete the chat from the sidebar (inline confirm): its row is
  //     gone, the app returns home, and the exported file stays.
  await cdp.evaluate(`document.querySelector(".chat-row.active .chat-delete-btn")?.click()`);
  await waitFor("delete confirmation", `!!document.querySelector(".chat-delete-text")`, 5000);
  await clickWhenReady("confirm Delete", "Delete", ".chat-row");
  await waitFor("chat deleted and home shown", `(() => {
    const field = document.querySelector("#composer-field");
    return (
      document.querySelectorAll(".chat-row").length === 0 &&
      !!field &&
      (field.getAttribute("placeholder") ?? "").includes("Describe an asset")
    );
  })()`, 10000);
  report.checks.chat_deleted_back_home = true;

  report.checks.no_page_exceptions = cdp.exceptions.length === 0;
  report.exceptions = cdp.exceptions;
  report.finishedAt = new Date().toISOString();
  report.totalMs = Date.now() - t0;
  if (REPORT_PATH) writeFileSync(REPORT_PATH, JSON.stringify(report, null, 2));
  ws.close();

  const failed = [];
  if (!report.checks.brief_pending_hint_shown) failed.push("working indicator was never shown");
  if (!report.checks.composer_free_while_working) failed.push("composer was locked while Molly worked in the background");
  if (!report.checks.no_type_below_hint) failed.push("card still shows the type-below hint");
  if (!report.checks.composer_connected_to_card) failed.push("composer placeholder not connected to the card");
  if (!report.checks.question_card_docked_to_composer) failed.push("question card is not docked to the composer");
  if (!report.checks.next_disabled_initially) failed.push("Next should start disabled");
  if (!report.checks.next_enabled_by_typed_answer) failed.push("typing did not enable Next");
  if (!report.checks.composer_cleared_after_answer) failed.push("composer was not cleared after the typed answer");
  if (!report.checks.cancelled_picture_stays_cancelled) failed.push("a cancelled picture came back");
  if (!report.checks.picture_prompt_stage_shown) failed.push("prompt curation stage was never shown");
  if (report.checks.reply_mentions_brief_card) failed.push("reply pointed at the brief card");
  if (EXPORT_DIR && !report.checks.exported_file_exists) failed.push("exported file missing");
  if (!report.checks.sidebar_title_named) failed.push("sidebar title still unnamed");
  if (!report.checks.chat_deleted_back_home) failed.push("deleting the chat did not return home");
  if (!report.checks.no_page_exceptions) failed.push(`page exceptions: ${cdp.exceptions.join("; ")}`);
  if (failed.length > 0) {
    console.error(`E2E FAILED: ${failed.join(" | ")}`);
    process.exit(1);
  }
  console.log("E2E PASSED");
}

main().catch((error) => {
  console.error(`E2E FAILED: ${error.message}`);
  process.exit(1);
});

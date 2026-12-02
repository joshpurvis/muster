// A refused answer on the isolated mock. Exercise the tab badge, row, next try and Undo
// through real RPC events, including the history loaded by a new window.
import { launch } from "./cdp.ts";

const [url, shots] = Deno.args;
if (!url || new URL(url).hostname !== "127.0.0.1") throw new Error("Pass the loopback mock URL");
const b = await launch(17864, await Deno.makeTempDir({ prefix: "muster-answer-retry-" }));
const M = "globalThis.__muster";
const rpc = (method: string, params: unknown = {}) =>
  b.eval(`${M}.rpc.call(${JSON.stringify(method)}, ${JSON.stringify(params)})`);
const badge = (n: string) => b.wait(`(document.querySelector('.questions-tab .tab-count')?.textContent ?? '') === '${n}'`);
const answered = async () => {
  await b.click(".questions-tab");
  await b.eval(`[...document.querySelectorAll('.qv-chip')].find(x => x.textContent.includes('Answered')).click()`);
  await b.wait("document.querySelector('.qv-row')");
};
try {
  await b.goto(url);
  await b.wait(`${M}?.windowId.value != null`);
  if ((await rpc("hello")).version !== "0.0.0-mock") throw new Error("Only the mock daemon is allowed");
  const ws = await rpc("workspace.add", { path: "/tmp", name: "release-notes" });
  await rpc("channel.create", { workspace_id: ws.id, name: "release", agent: "shell", window_id: await b.eval(`${M}.windowId.value`) });
  await b.wait("document.querySelector('.questions-tab')");
  const q = await rpc("mock.question_post", {
    asker_session: 1, asker: "QA agent", question: "Which test results should the release notes include?",
    context: "The QA agent is preparing the release notes.", options: [{ text: "Include both reports" }], pick: ["a"],
  });
  const delivery = (d: unknown) => rpc("mock.question_delivery", { id: q.id, delivery: d });
  await badge("1");
  await b.click(".questions-tab");
  await b.click(".qv-btn.primary");
  await delivery({ status: "refused", note: "daily cap", retry_at: new Date().setHours(5, 40, 0, 0) });
  await badge("");
  await answered();
  await b.wait("document.querySelector('.qv-warn')?.textContent.includes('Muster tries again at 05:40')");
  await delivery({ status: "refused", note: "the agent was removed" });
  await badge("1");
  await b.wait("document.querySelector('.qv-row .delivery-failed')?.textContent === 'Not delivered'");
  await b.goto(url);
  await badge("1");
  await answered();
  await b.wait("document.querySelector('.qv-row .delivery-failed')");
  await b.eval(`[...document.querySelectorAll('.qv-acts button')].find(x=>x.textContent==='Undo').click()`);
  await b.wait("document.querySelector('.qv-btn.primary')");
  await badge("1");
  await b.click(".qv-btn.primary");
  await delivery({ status: "delivered", to: "QA agent" });
  await badge("");
  await answered();
  await b.wait("!document.querySelector('.qv-row .delivery-failed') && document.querySelector('.qv-fate')?.textContent.includes('read it')");
  console.log("Passed: retry time, failed row and badge, reload, Undo, re-answer and delivery.");
} catch (e) {
  if (shots) await b.shot(`${shots}/answer-retry-failed.png`).catch(() => {});
  throw e;
} finally {
  await b.close();
}

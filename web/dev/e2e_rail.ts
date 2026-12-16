// Run against a fresh isolated dev mock with a separate Chromium profile.
import { launch } from "./cdp.ts";
const [url, profile, port] = Deno.args;
const origin = new URL(url);
if (
  origin.hostname !== "127.0.0.1" || !profile || !Number(port) ||
  (await (await fetch(new URL("/api/health", url))).json()).version !== "mock"
) throw Error("Expected a local mock, profile directory and CDP port");
const b = await launch(Number(port), profile);
const wait = (sel: string) => b.wait("document.querySelector(" + JSON.stringify(sel) + ") != null");
const count = (n: number) => b.wait("document.querySelectorAll('.a-card').length===" + n);
const dismiss = () => b.eval("document.querySelectorAll('.toast-x').forEach(e=>e.click())");
try {
  await b.size(1440, 900);
  await b.goto(url);
  await b.wait("globalThis.__muster?.windowId.value != null");
  await b.eval(`(async()=>{
    const m=globalThis.__muster;
    const w=await m.rpc.call("workspace.add",{path:"/tmp",name:"Northstar"});
    await m.rpc.call("channel.create",{workspace_id:w.id,window_id:m.windowId.value,name:"Checkout total",agent:"codex",prompt:"Review the order total."});
    await m.rpc.call("mock.rail_seed",{});
  })()`);
  await count(8);
  await dismiss();
  await b.key("Alt+i");
  await b.wait("!document.querySelector('.action-rail,.questions-tab,.prs-tab')");
  await b.key("Alt+i");
  await wait(".action-rail.right");
  await b.eval("document.querySelector('.rail-edge').focus()");
  await b.key("Left");
  await wait('.rail-edge[aria-valuenow="320"]');
  await b.click(".a-types button:last-child");
  await count(3);
  await b.eval(
    "const project=document.querySelector('.a-view select');project.value='Beacon';project.dispatchEvent(new Event('change',{bubbles:true}))",
  );
  await count(1);
  await b.eval("project.value='';project.dispatchEvent(new Event('change',{bubbles:true}))");
  await b.click(".a-types button:first-child");
  await count(8);
  await b.click(".a-card [aria-label=Snooze]");
  await b.type("2 hours");
  await b.key("Enter");
  await count(7);
  await b.click(".snz");
  await count(3);
  await b.click(".a-card button");
  await count(2);
  await b.click(".snz");
  await count(8);
  await b.eval("globalThis.__muster.rpc.call('card.snooze',{id:1,snoozed_until:Date.now()+1200})");
  await count(7);
  await count(8);
  console.log("Rail filters, keyboard, snooze, wake and automatic return passed");
  await b.click("[data-kind=pr] .a-start");
  await wait(".card-panel-view video");
  await b.wait("document.querySelector('video')?.duration>2");
  await b.eval("const clip=document.querySelector('video');clip.muted=true;clip.play()");
  await b.wait("clip.currentTime>0.1");
  await b.eval("clip.pause();clip.currentTime=2.2");
  await b.wait("!clip.seeking && clip.currentTime>=2");
  await b.click(".photo");
  await wait(".qv-lightbox");
  await b.key("Escape");
  await b.wait("!document.querySelector('.qv-lightbox')");
  await b.sleep(800);
  const merge = await b.rect(".pm-merge");
  await b.click(".pm-merge");
  await wait(".pm-cancel");
  const cancel = await b.rect(".pm-cancel");
  if (!merge || !cancel || Math.abs(merge.x - cancel.x) > 2 || Math.abs(merge.y - cancel.y) > 2) {
    throw new Error("Cancel moved away from Merge");
  }
  await b.click(".pm-cancel");
  await wait(".pm-merge");
  console.log("Video playback and seeking, zoom and merge cancellation passed");
  await b.click("[data-kind=question] .a-start");
  await wait(".answer .qv-opt");
  await b.click(".answer .qv-opt:nth-child(2)");
  await b.click(".answer .qv-btn.primary");
  await wait(".toast-action");
  await b.click(".toast-action");
  await wait(".answer .qv-opt");
  await count(8);
  await b.click(".rh-btn");
  await wait(".action-rail.left");
  await b.click("[data-kind=card] .a-start");
  await wait(".step input");
  await b.click(".cbtn");
  await wait(".cbtn.done");
  await b.eval("document.querySelector('.step').scrollIntoView({block:'center'})");
  await b.click(".step input");
  await wait(".step input:checked");
  await b.wait("document.querySelector('.step:has(:checked)') && !document.querySelector('.toast-action')");
  await dismiss();
  const n = await b.eval("globalThis.__muster.windowSessions.value.length");
  await b.click(".a-dock [aria-label=Discuss]");
  await b.wait("globalThis.__muster.windowSessions.value.length===" + (n + 1));
  await dismiss();
  await b.click(".a-dock .btn.primary");
  await count(7);
  await b.click(".a-card [aria-label=Reject]");
  await b.click(".card-pop .quick button");
  await b.click(".card-pop .danger");
  await count(6);
  await b.sleep(700);
  await b.goto("about:blank");
  await b.goto(url);
  await wait('.action-rail.left .rail-edge[aria-valuenow="320"]');
  await wait(".card-panel-view .step input:checked");
  await count(6);
  console.log("Window layout and step progress survived reload");
  console.log("Answer undo, docking, copying, checklist, fresh discussion, completion and rejection passed");
} catch (e) {
  console.error(b.console.slice(-5), await b.eval("document.body.innerText.slice(-1600)"));
  throw e;
} finally {
  await b.close();
}

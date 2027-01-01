// The window's Blocked log (blocked_model.ts), connected to its backend.
import { BlockedLog } from "./blocked_model.ts";
import { rpc } from "./rpc.ts";

export const blocked = new BlockedLog((method, params) => rpc.call(method, params));

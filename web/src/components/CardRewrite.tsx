import type { CardRewrite } from "../types.ts";

export function RewriteLine({ card }: { card: CardRewrite }) {
  const mark = card.rewritten;
  return mark && "fallback" in mark ? <p class="cw-line">Not rewritten: {mark.fallback}</p> : null;
}

// Keep the structure and ordering of the fact pack, including optional fields and option costs.
function Original({ value, field }: { value: unknown; field?: string }) {
  if (Array.isArray(value)) return <ol type={field === "options" ? "a" : "1"}>{value.map((v, i) => <li key={i}><Original value={v} /></li>)}</ol>;
  if (value && typeof value === "object") {
    return <dl>{Object.entries(value).map(([k, v]) => <div key={k}><dt>{k.replaceAll("_", " ")}</dt>
      <dd><Original value={v} field={k} /></dd></div>)}</dl>;
  }
  return <>{value == null ? "" : String(value)}</>;
}

export function RewriteDetails({ card }: { card: CardRewrite }) {
  const mark = card.rewritten;
  if (mark && "fallback" in mark && mark.problems?.length) {
    return <ul>{mark.problems.map((p, i) => <li key={i}>{p}</li>)}</ul>;
  }
  return card.asked_as ? <details class="cw-original"><summary>Asker's own words</summary>
    <Original value={card.asked_as} /></details> : null;
}

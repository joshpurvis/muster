// Selected text must be unmistakable and readable, in both themes, on every surface: white on violet at
// 4.5:1 or more, and the violet itself at 3:1 or more against what is behind it. (Until Dec 2026 the
// highlight was the accent at 12-14% opacity, which was nearly invisible.) Reads the tokens straight
// from the stylesheets of the desktop, the phone and the panel kit.

function check(cond: unknown, msg: string): asserts cond {
  if (!cond) throw new Error(msg);
}

const read = async (path: string) =>
  (await Deno.readTextFile(new URL(path, import.meta.url))).replace(/\/\*[\s\S]*?\*\//g, "");
const desktop = await read("./styles.css");
const cards = await read("./cards.css");
const phone = await read("./m/mobile.css");
const kit = await read("./panels/kit/kit.css");

type Tokens = Record<string, string>;
type Rgb = [number, number, number];

/** The custom properties of the first rule that starts with `selector` after `from`. */
function tokens(css: string, selector: string, from = ""): Tokens {
  const start = css.indexOf(selector, css.indexOf(from));
  check(start >= 0, `no rule ${selector}`);
  const body = css.slice(css.indexOf("{", start) + 1, css.indexOf("}", start));
  return Object.fromEntries([...body.matchAll(/--([\w-]+):\s*([^;]+);/g)].map((m) => [m[1], m[2].trim()]));
}

/** #rgb, #rrggbb or rgba(r, g, b, a). */
function parse(color: string | undefined): { rgb: Rgb; a: number } {
  check(color, "a colour token is missing");
  if (color.startsWith("#")) {
    const hex = color.length === 4 ? color.slice(1).replace(/./g, "$&$&") : color.slice(1);
    check(/^[0-9a-f]{6}$/i.test(hex), `${color} is not an opaque hex colour`);
    return { rgb: [0, 2, 4].map((i) => parseInt(hex.slice(i, i + 2), 16)) as Rgb, a: 1 };
  }
  const n = color.match(/^rgba\(([^)]+)\)$/)?.[1].split(",").map(Number);
  check(n?.length === 4 && n.every(Number.isFinite), `cannot read the colour ${color}`);
  return { rgb: n.slice(0, 3) as Rgb, a: n[3] };
}

/** `color` as painted on the opaque `under`. */
function painted(color: string, under: string): Rgb {
  const { rgb, a } = parse(color);
  const back = parse(under).rgb;
  return rgb.map((c, i) => c * a + back[i] * (1 - a)) as Rgb;
}

/** WCAG 2 contrast. */
function contrast(a: Rgb, b: Rgb): number {
  const lum = (rgb: Rgb) => {
    const [r, g, bl] = rgb.map((v) => v / 255).map((c) => c <= 0.03928 ? c / 12.92 : ((c + 0.055) / 1.055) ** 2.4);
    return 0.2126 * r + 0.7152 * g + 0.0722 * bl;
  };
  const [x, y] = [lum(a), lum(b)].sort((m, n) => n - m);
  return (x + 0.05) / (y + 0.05);
}

function atLeast(min: number, a: Rgb, b: Rgb, what: string) {
  const c = contrast(a, b);
  check(c >= min, `${what} is ${c.toFixed(2)}:1, needs ${min}:1`);
}

const APP = ["bg-0", "bg-1", "bg-2", "bg-3", "bg-4", "bg-overlay", "term-bg"];
const KIT = ["mk-canvas", "mk-surface", "mk-raised", "mk-sunken"];
const APP_NAMES = { bg: "selection-bg", fg: "selection-fg", media: "selection-media" };
const KIT_NAMES = { bg: "mk-select", fg: "mk-on-select", media: "mk-select-media" };

const desktopDark = tokens(desktop, ':root[data-theme="dark"]');
const desktopLight = { ...desktopDark, ...tokens(desktop, ':root[data-theme="light"]') };
const phoneDark = tokens(phone, ":root");
const phoneLight = { ...phoneDark, ...tokens(phone, ":root", "prefers-color-scheme: light") };
const kitDark = tokens(kit, ':root, [data-theme="dark"]');
const kitLight = { ...kitDark, ...tokens(kit, '[data-theme="light"]') };
// The card panel sets its own --mk surfaces and selects with the desktop's tokens.
const cardSurfaces = [...cards.matchAll(/--(?:mk-canvas|mk-surface|mk-raised|mk-sunken):(#[0-9a-f]{3,6})/gi)].map((m) => m[1]);

const SHEETS = [
  { name: "desktop dark", t: desktopDark, surfaces: APP, names: APP_NAMES },
  { name: "desktop light", t: desktopLight, surfaces: APP, names: APP_NAMES },
  { name: "phone dark", t: phoneDark, surfaces: APP, names: APP_NAMES },
  { name: "phone light", t: phoneLight, surfaces: APP, names: APP_NAMES },
  { name: "kit dark", t: kitDark, surfaces: KIT, names: KIT_NAMES },
  { name: "kit light", t: kitLight, surfaces: KIT, names: KIT_NAMES },
];

Deno.test("selection: the light and dark tokens were really read", () => {
  check(desktopDark["bg-0"] !== desktopLight["bg-0"], "desktop themes differ");
  check(phoneDark["bg-0"] !== phoneLight["bg-0"], "phone themes differ");
  check(kitDark["mk-canvas"] !== kitLight["mk-canvas"], "kit themes differ");
  check(cardSurfaces.length === 8, `cards.css: 4 surfaces in 2 themes, found ${cardSurfaces.length}`);
});

Deno.test("selection: white text at 4.5:1 on a violet that stands out at 3:1 on every surface", () => {
  for (const { name, t, surfaces, names } of SHEETS) {
    for (const s of surfaces) {
      const bg = painted(t[names.bg], t[s]);
      atLeast(4.5, parse(t[names.fg]).rgb, bg, `${name}: selected text on --${s}`);
      atLeast(3, bg, parse(t[s]).rgb, `${name}: the highlight against --${s}`);
    }
  }
  const light = (hex: string) => contrast(parse(hex).rgb, [0, 0, 0]) > 10;
  for (const s of cardSurfaces) {
    const t = light(s) ? desktopLight : desktopDark;
    const bg = painted(t["selection-bg"], s);
    atLeast(4.5, parse(t["selection-fg"]).rgb, bg, `card panel: selected text on ${s}`);
    atLeast(3, bg, parse(s).rgb, `card panel: the highlight against ${s}`);
  }
});

Deno.test("selection: never fully opaque (WebKitGTK turns that navy), and pictures stay visible", () => {
  for (const { name, t, names } of SHEETS) {
    const { a } = parse(t[names.bg]);
    check(a >= 0.95 && a < 1, `${name}: --${names.bg} has alpha ${a}; keep it from 0.95 to just under 1`);
    const media = parse(t[names.media]).a;
    check(media >= 0.3 && media <= 0.6, `${name}: --${names.media} has alpha ${media}; keep it from 0.3 to 0.6`);
  }
});

Deno.test("selection: every ::selection rule uses the tokens", () => {
  for (const [name, css, names] of [["styles.css", desktop, APP_NAMES], ["cards.css", cards, APP_NAMES], ["mobile.css", phone, APP_NAMES], ["kit.css", kit, KIT_NAMES]] as const) {
    const rules = [...css.matchAll(/([^{}]*::selection[^{}]*)\{([^}]*)\}/g)].map((m) => [m[1].trim(), m[2].replace(/\s+/g, "")]);
    check(name === "cards.css" ? rules.length === 0 : rules.length === 2, `${name}: ${rules.length} ::selection rules`);
    for (const [sel, body] of rules) {
      const want = sel.includes("img")
        ? `background:var(--${names.media});`
        : `background:var(--${names.bg});color:var(--${names.fg});fill:var(--${names.fg});`;
      check(body === want, `${name}: ${sel} { ${body} } should be ${want}`);
    }
  }
});

Deno.test("selection: the phone has the desktop's colours", () => {
  for (const [d, p, theme] of [[desktopDark, phoneDark, "dark"], [desktopLight, phoneLight, "light"]] as const) {
    for (const k of ["selection-bg", "selection-fg", "selection-media", "term-selection", "term-selection-inactive"]) {
      check(d[k] && d[k] === p[k], `${theme}: --${k} is ${d[k]} on the desktop, ${p[k]} on the phone`);
    }
  }
});

Deno.test("terminal: selected text is readable, and focused, unfocused and found text differ", () => {
  for (const [t, theme] of [[desktopDark, "dark"], [desktopLight, "light"]] as const) {
    const [bg, fg, white] = [t["term-bg"], t["term-fg"], t["selection-fg"]].map((c) => parse(c).rgb);
    const [active, inactive, match] = ["term-selection", "term-selection-inactive", "term-match"].map((k) => parse(t[k]).rgb);
    atLeast(4.5, white, active, `${theme}: selected text`);
    atLeast(4.5, white, inactive, `${theme}: selected text in an unfocused terminal`);
    atLeast(3, active, bg, `${theme}: the selection against the terminal`);
    atLeast(2, inactive, bg, `${theme}: the unfocused selection against the terminal`);
    atLeast(1.3, active, inactive, `${theme}: focused against unfocused selection`);
    atLeast(4.5, fg, match, `${theme}: a found match's text`);
    // The current match is drawn as an unfocused selection: violet (blue over red and green) beside amber.
    check(inactive[2] > inactive[1] && match[2] < match[1], `${theme}: a match has the selection's hue`);
  }
});

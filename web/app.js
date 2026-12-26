// 工作動態白板。只顯示狀態，唯一會送出的動作是逗小動物。
"use strict";

const WALL = document.body.dataset.page === "wall";
const calm = matchMedia("(prefers-reduced-motion: reduce)");
const $ = (id) => document.getElementById(id);

/** 建立元素。文字一律當成純文字，不會被解讀成 HTML。 */
function el(tag, props, ...kids) {
  const n = Object.assign(document.createElement(tag), props);
  n.append(...kids.filter((k) => k !== null && k !== undefined && k !== ""));
  return n;
}

// ------------------------------------------------------------------ 語言

/** 從原文找翻譯。中文就是原文，所以是空的。和終端機用同一份。 */
let words = {};
const LANG = document.documentElement.lang;
const ZH = LANG.startsWith("zh");
const t = (zh) => words[zh] ?? zh;

/** 和終端機的 trf! 一樣：`{}` 依序填入，`{1}` 指定第幾個，`{0|file|files}` 依數量選單複數。 */
function fill(text, args) {
  let next = 0;
  return text.replace(/\{\{|\}\}|\{(\d*)(?:\|([^|}]*)\|([^}]*))?\}/g, (all, n, one, many) => {
    if (all === "{{" || all === "}}") return all[0];
    const arg = args[n === "" ? next++ : Number(n)] ?? "";
    return one === undefined ? String(arg) : String(arg) === "1" ? one : many;
  });
}
const tf = (zh, ...args) => fill(t(zh), args);
const list = (items) => items.join(!ZH ? ", " : "、");

/** hub 送來的文字是原文加參數，用 \u0001 開頭標出來，到這裡才換成看的人的語言。 */
function show(text) {
  let out = "";
  for (let i = 0; i < text.length;) {
    const from = text.indexOf("\u0001", i);
    if (from < 0) return out + text.slice(i);
    out += text.slice(i, from);
    let [quoted, end] = [false, from + 1];
    for (; end < text.length; end++) {
      const c = text[end];
      if (quoted) { if (c === "\\") end++; else if (c === '"') quoted = false; }
      else if (c === '"') quoted = true;
      else if (c === "]") break;
    }
    try {
      const [zh, ...args] = JSON.parse(text.slice(from + 1, end + 1));
      const all = args.map(show);
      out += zh === "、" ? list(all) : tf(zh, ...all);
    } catch { out += text.slice(from + 1, end + 1); }
    i = end + 1;
  }
  return out;
}
const shown = (_, v) => (typeof v === "string" && v.includes("\u0001") ? show(v) : v);

/** 內容真的不同才改，避免打斷選取與動畫。 */
function set(node, text) {
  if (node.textContent !== text) node.textContent = text;
}

// ------------------------------------------------------------------ 文字

const STAGES = () => [["todo", t("待辦")], ["approval", t("等核准")], ["running", t("執行中")], ["done", t("完成")]];
const LABELS = () => ({
  held: [t("待命"), "amber"], offline: [t("等對方上線"), ""], no_one: [t("還沒有人能接"), "amber"],
  queued: [t("等機器空位"), ""], preparing: [t("準備中"), ""], lost: [t("等執行者回來"), "red"],
  answered: [t("已回答"), "green"], review: [t("待檢查"), "amber"], no_change: [t("沒有改動"), ""],
  failed: [t("失敗"), "red"], cancelled: [t("已取消"), ""],
});
const MOODS = () => [["idle", t("在座位")], ["work", t("工作中")], ["wait", t("等他回")], ["sleep", t("暫離")]];

let skew = 0;
const now = () => Date.now() / 1000 + skew;

function span(secs) {
  const m = Math.max(0, Math.floor(secs / 60));
  if (m < 1) return t("不到 1 分");
  if (m < 60) return tf("{} 分", m);
  const h = Math.floor(m / 60);
  if (h >= 24) return tf("{} 天", Math.floor(h / 24));
  return m % 60 ? tf("{} 時 {} 分", h, m % 60) : tf("{} 時", h);
}
const ago = (at) => (now() - at < 60 ? t("剛剛") : tf("{}前", span(now() - at)));
const two = (n) => String(n).padStart(2, "0");
const clock = (at) => { const d = new Date(at * 1000); return `${two(d.getHours())}:${two(d.getMinutes())}`; };
const day = (at) => { const d = new Date(at * 1000); return `${d.getMonth() + 1}/${d.getDate()}`; };
const money = (cents) => `$${(cents / 100).toFixed(2)}`;
const seat = (m) => (m.online ? Math.max(0, ["idle", "work", "wait", "sleep"].indexOf(m.mood)) : 3);

/** 點陣字的大小要讓每個點剛好落在整數個螢幕像素上。 */
function fitType() {
  const unit = 12 / (devicePixelRatio || 1);
  const phone = innerWidth <= 620;
  const sizes = WALL ? [22, 40, 48] : phone ? [13, 20, 26] : [14, 23, 36];
  sizes.forEach((px, i) => {
    document.documentElement.style.setProperty(`--p${i + 1}`, `${Math.max(1, Math.round(px / unit)) * unit}px`);
  });
}

// ------------------------------------------------------------------ 點陣圖

const art = { all: new Map(), scarves: [], cache: new Map(), first: null };

function learn(data) {
  art.scarves = data.scarves;
  for (const s of data.sprites) {
    [s.name, s.say] = [t(s.name), s.say.map(t)];
    art.all.set(s.id, s);
    if (s.pet && !art.first) art.first = s;
  }
}
const species = (id) => { const s = art.all.get(id); return s && s.pet ? s : art.first; };

/** 畫好一格並留著重複使用。 */
function bitmap(s, frame, blink, scarf, flip) {
  const key = `${s.id}/${frame}/${+blink}/${scarf}/${+flip}`;
  let c = art.cache.get(key);
  if (c) return c;
  let rows = s.frames.stand;
  if (frame === "walk" && s.frames.walk) rows = rows.slice(0, -s.frames.walk.length).concat(s.frames.walk);
  else if (s.frames[frame]) rows = s.frames[frame];
  const shut = new Map(blink ? s.blink : []);
  c = document.createElement("canvas");
  c.width = rows[0].length;
  c.height = rows.length;
  const g = c.getContext("2d");
  rows.forEach((row, y) => [...row].forEach((ch, x) => {
    if (ch === ".") return;
    ch = shut.get(ch) || ch;
    const rgb = ch === "s" && s.pet ? art.scarves[scarf % art.scarves.length] : s.palette[ch];
    g.fillStyle = `rgb(${rgb.join()})`;
    g.fillRect(flip ? c.width - 1 - x : x, y, 1, 1);
  }));
  art.cache.set(key, c);
  return c;
}

const pictures = new Map();
function picture(key, draw) {
  if (!pictures.has(key)) pictures.set(key, draw().toDataURL());
  return pictures.get(key);
}
const portrait = (pet) => {
  const s = species(pet.species);
  return picture(`${s.id}${pet.scarf}`, () => bitmap(s, "stand", false, pet.scarf, false));
};
/** 圓形磁鐵：上面受光、下面有陰影。`rgb` 是 null 時只畫外框。 */
const magnet = (rgb) => picture(`m${rgb}`, () => {
  const c = document.createElement("canvas");
  c.width = c.height = 9;
  const g = c.getContext("2d");
  const tone = (k) => (rgb ? `rgb(${rgb.map((v) => Math.round(Math.min(255, v * k))).join()})` : "#b9c4c0");
  const inside = (x, y) => (x - 4) ** 2 + (y - 4) ** 2 <= 18;
  for (let y = 0; y < 9; y++) {
    for (let x = 0; x < 9; x++) {
      if (!inside(x, y)) continue;
      const edge = [[1, 0], [-1, 0], [0, 1], [0, -1]].some(([a, b]) => !inside(x + a, y + b));
      if (!rgb && !edge) continue;
      g.fillStyle = tone(edge ? (y > 4 ? 0.6 : 0.8) : 1);
      g.fillRect(x, y, 1, 1);
    }
  }
  if (rgb) {
    g.fillStyle = "#ffffffc0";
    g.fillRect(2, 2, 2, 1);
    g.fillRect(2, 3, 1, 1);
  }
  return c;
});

// ------------------------------------------------------------------ 動物

const HIGH = 44;
const WIDE = 20;
const BEAT = 100;

class Animal {
  constructor(m, x) {
    Object.assign(this, { id: m.id, x, y: 0, vy: 0, goal: x, left: Math.random() < 0.5, rest: Math.random() * 40 });
    Object.assign(this, { hearts: 0, snack: 0, hop: 0, sayLeft: 0, errand: null, food: null, held: false, bubble: null });
    this.tag = $("tags").appendChild(el("span"));
    this.meet(m);
  }

  meet(m) {
    this.pet = m.pet;
    this.mood = m.online ? m.mood : "sleep";
    this.sprite = species(m.pet.species);
    set(this.tag, m.name || "");
  }

  leave() {
    this.tag.remove();
    if (this.bubble) this.bubble.remove();
  }

  says(text) {
    if (WALL) return;
    this.sayLeft = Math.min(90, 30 + text.length * 2);
    this.saidAt = performance.now();
    if (!this.bubble) this.bubble = $("talk").appendChild(el("div", { className: "bubble" }));
    this.bubble.textContent = text.length > 26 ? `${text.slice(0, 25)}…` : text;
  }

  react(poke) {
    if (poke === "pat") [this.hearts, this.hop] = [18, 8];
    else if (poke === "snack") this.snack = 34;
    else this.hop = 12;
    this.goal = this.x;
    this.rest = 30;
  }

  get walking() { return Math.abs(this.goal - this.x) >= 0.5; }
  get busy() { return this.held || this.errand || this.food || this.y > 0; }

  step(scene) {
    for (const k of ["hearts", "snack", "hop", "sayLeft", "rest"]) if (this[k] > 0) this[k]--;
    if (this.sayLeft <= 0 && this.bubble) { this.bubble.remove(); this.bubble = null; }
    if (this.held || this.y > 0) return;
    this.run(scene);
    if (this.walking) {
      const d = this.goal - this.x;
      const speed = this.errand || this.food ? 3 : 1;
      this.left = d < 0;
      this.x += Math.max(-speed, Math.min(speed, d));
    } else if (!this.busy && this.rest <= 0 && this.mood === "idle" && !calm.matches) {
      this.rest = 30 + Math.random() * 120;
      this.goal = scene.roomy(this);
    }
    this.x = Math.max(0, Math.min(scene.w - WIDE, this.x));
  }

  /** 正在送東西或去吃零食時，決定下一步往哪裡走。 */
  run(scene) {
    if (this.food) {
      if (!scene.snacks.includes(this.food)) { this.food = null; return; }
      const at = this.food.x - (this.x < this.food.x ? this.sprite.frames.stand[0].length - 2 : 4);
      this.goal = Math.max(0, Math.min(scene.w - WIDE, at));
      if (Math.abs(this.goal - this.x) < 2 && this.food.y <= 0) {
        this.left = this.food.x < this.x + 8;
        scene.eat(this);
      }
      return;
    }
    const e = this.errand;
    if (!e) return;
    const to = e.back ? null : scene.pets.get(e.to);
    if (to) {
      this.goal = Math.max(0, Math.min(scene.w - WIDE, to.x + (this.x < to.x ? -17 : 17)));
      if (Math.abs(this.goal - this.x) < 2) {
        e.back = true;
        if (e.then) to.react(e.then);
      }
    } else {
      this.goal = e.home;
      if (Math.abs(e.home - this.x) < 2) this.errand = null;
    }
  }

  draw(g, beat) {
    const s = this.sprite;
    const asleep = this.mood === "sleep" && !this.busy && !this.hop && !this.hearts && !this.snack;
    const typing = this.mood === "work" && !this.walking && !this.busy && !this.snack;
    const kick = this.held || this.y > 0;
    const frame = asleep ? "sleep" : (this.walking && !kick && beat % 4 > 1) || (kick && beat % 2) ? "walk" : "stand";
    const blink = !asleep && !kick && (beat + this.id.length * 7 + this.sprite.id.length * 5) % 41 < 2;
    const pic = bitmap(s, frame, blink, this.pet.scarf, this.left);
    const hop = this.hop > 0 && this.hop % 4 >= 2 && !calm.matches ? 2 : 0;
    const nod = typing && beat % 8 > 3 && !calm.matches ? 1 : 0;
    const x = Math.round(this.x);
    const floor = HIGH - Math.round(this.y) - hop;
    const top = floor - pic.height;
    if (nod) {
      // 只有上半身點頭，腳不會陷進鋁框裡
      const legs = s.frames.walk.length;
      g.drawImage(pic, 0, pic.height - legs, pic.width, legs, x, floor - legs, pic.width, legs);
      g.drawImage(pic, 0, 0, pic.width, pic.height - legs, x, top + 1, pic.width, pic.height - legs);
    } else {
      g.drawImage(pic, x, top);
    }
    [this.top, this.w, this.h] = [top, pic.width, pic.height];
    const face = this.left ? x : x + pic.width;
    const prop = (id, px, bottom) => {
      const p = bitmap(art.all.get(id), "stand", false, 0, false);
      g.drawImage(p, Math.max(0, Math.min(g.canvas.width - p.width, Math.round(px))), Math.max(0, bottom - p.height));
    };
    if (this.errand && !this.errand.back && this.errand.carry) prop(this.errand.carry, x + pic.width / 2 - 4, top + 3);
    if (this.snack > 0) prop(this.snack > 16 ? "cookie" : "crumb", this.left ? face - 6 : face - 2, HIGH);
    else if (typing) prop("laptop", this.left ? face - 7 : face - 3, HIGH);
    if (this.hearts > 0) {
      const up = (18 - this.hearts) * 0.7;
      prop("heart", this.left ? x + pic.width - 6 : x - 2, top + 8 - up);
      if (this.hearts < 14) prop("heart", this.left ? x + pic.width + 1 : x - 9, top + 12 - up);
    } else if (asleep) prop("zed", face - 3, top + 3 - (Math.floor(beat / 7) % 3));
    else if (this.mood === "wait" && !this.busy && !this.bubble && beat % 16 < 12) prop("alert", face - 5, top - 1);
  }
}

class Scene {
  constructor() {
    this.canvas = $("scene");
    this.g = this.canvas.getContext("2d");
    this.pets = new Map();
    this.snacks = [];
    this.beat = 0;
    this.last = this.beatAt = 0;
    if (!WALL) {
      this.canvas.classList.add("can");
      this.canvas.addEventListener("pointerdown", (e) => this.down(e));
      this.canvas.addEventListener("pointermove", (e) => this.move(e));
      for (const k of ["pointerup", "pointercancel"]) this.canvas.addEventListener(k, (e) => this.up(e));
    }
    requestAnimationFrame((t) => this.frame(t));
  }

  /** 人多的時候縮小，盡量讓每一隻都有位置。 */
  resize() {
    const wide = $("ledge").clientWidth;
    const n = Math.max(3, this.pets.size);
    const least = WALL ? 4 : wide < 700 ? 2 : 3;
    let s = WALL ? 8 : 4;
    while (s > least && n * WIDE * s > wide) s--;
    const w = Math.floor(wide / s);
    if (s === this.s && w === this.w) return;
    const k = this.w ? w / this.w : 1;
    [this.s, this.w] = [s, w];
    this.canvas.width = w;
    this.canvas.height = HIGH;
    this.canvas.style.width = `${w * s}px`;
    this.canvas.style.height = `${HIGH * s}px`;
    for (const p of this.pets.values()) p.x = p.goal = Math.min(w - WIDE, p.x * k);
  }

  people(members) {
    for (const [id, p] of this.pets) if (!members.some((m) => m.id === id)) { p.leave(); this.pets.delete(id); }
    const fresh = members.filter((m) => !this.pets.has(m.id));
    const spots = members.length;
    for (const m of members) if (this.pets.has(m.id)) this.pets.get(m.id).meet(m);
    for (const m of fresh) this.pets.set(m.id, new Animal(m, 0));
    this.resize();
    for (const m of fresh) {
      const p = this.pets.get(m.id);
      const room = this.w - WIDE - (WALL ? 0 : 12);
      p.x = p.goal = Math.max(0, Math.round((room * members.indexOf(m)) / Math.max(1, spots - 1)));
    }
  }

  /** 附近比較空的位置。 */
  roomy(me) {
    const others = [...this.pets.values()].filter((p) => p !== me).map((p) => p.goal);
    let [best, most] = [me.x, -1];
    for (let i = 0; i < 6; i++) {
      const x = Math.max(0, Math.min(this.w - WIDE - (WALL ? 0 : 10), me.x + (Math.random() - 0.5) * 60));
      const gap = Math.min(...others.map((o) => Math.abs(o - x)), 40);
      if (gap > most) [best, most] = [x, gap];
    }
    return Math.round(best);
  }

  visit(from, to, carry, then) {
    const p = this.pets.get(from);
    if (from === to || !p || p.held || !this.pets.has(to)) return;
    p.errand = { to, carry, then, home: p.errand ? p.errand.home : p.x, back: false };
  }

  // ---- 零食

  toss(x, y) {
    if (this.snacks.length < 4) this.snacks.push({ x, y, vy: y > 6 ? 0 : 60 });
  }

  eat(p) {
    this.snacks = this.snacks.filter((s) => s !== p.food);
    p.food = null;
    p.react("snack");
    poke(p.id, "snack");
  }

  /** 每一份零食由最近、醒著、有空的動物去吃。 */
  invite() {
    for (const s of this.snacks) {
      const all = [...this.pets.values()];
      if (all.some((p) => p.food === s)) continue;
      const free = all.filter((p) => !p.busy && !p.snack && p.mood !== "sleep");
      free.sort((a, b) => Math.abs(a.x - s.x) - Math.abs(b.x - s.x));
      if (free[0]) free[0].food = s;
    }
  }

  // ---- 滑鼠與觸控

  at(e) {
    const r = this.canvas.getBoundingClientRect();
    return [((e.clientX - r.left) / r.width) * this.w, HIGH - ((e.clientY - r.top) / r.height) * HIGH];
  }

  under([x, y]) {
    const list = this.order().reverse();
    return list.find((p) => x >= p.x - 1 && x <= p.x + p.w + 1 && y >= p.y - 1 && y <= p.y + p.h + 2);
  }

  onBag([x, y]) { return x >= this.w - 11 && y <= 10; }

  down(e) {
    const at = this.at(e);
    const pet = this.under(at);
    if (pet) this.grab = { pet, from: at, dx: at[0] - pet.x, dy: at[1] - pet.y, moved: false };
    else if (this.onBag(at)) this.toss(Math.round(20 + Math.random() * (this.w - 50)), 34);
    else return;
    this.canvas.setPointerCapture(e.pointerId);
  }

  move(e) {
    const at = this.at(e);
    const h = this.grab;
    if (!h) {
      this.canvas.style.cursor = this.under(at) ? "grab" : this.onBag(at) ? "pointer" : "default";
      return;
    }
    if (!h.moved && Math.hypot(at[0] - h.from[0], at[1] - h.from[1]) * this.s < 6) return;
    if (!h.moved) {
      h.moved = h.pet.held = true;
      h.pet.errand = h.pet.food = null;
      this.canvas.classList.add("held");
    }
    h.pet.x = Math.max(0, Math.min(this.w - WIDE, at[0] - h.dx));
    h.pet.y = Math.max(0, Math.min(HIGH - 14, at[1] - h.dy));
    h.pet.goal = h.pet.x;
  }

  up(e) {
    const h = this.grab;
    if (!h) return;
    this.grab = null;
    this.canvas.classList.remove("held");
    if (h.moved) Object.assign(h.pet, { held: false, vy: 0, goal: h.pet.x, rest: 30 });
    else if (e.type === "pointerup") pat(h.pet);
  }

  // ---- 每一格

  order() {
    const rank = (p) => (p.held ? 3 : p.busy ? 2 : p.mood === "sleep" ? 0 : 1);
    return [...this.pets.values()].sort((a, b) => rank(a) - rank(b));
  }

  frame(t) {
    requestAnimationFrame((x) => this.frame(x));
    const dt = Math.min(0.05, (t - this.last) / 1000);
    this.last = t;
    if (!this.w) return;
    let live = Boolean(this.grab);
    for (const p of [...this.pets.values(), ...this.snacks]) {
      if (p.held || (p.y <= 0 && p.vy <= 0)) continue;
      live = true;
      p.vy -= 260 * dt;
      p.y += p.vy * dt;
      if (p.y <= 0) {
        // 落地時彈一下
        p.vy = p.vy < -40 ? p.vy * -0.35 : 0;
        p.y = p.vy > 0 ? 0.01 : 0;
      }
    }
    if (t - this.beatAt >= BEAT) {
      this.beatAt = t;
      this.beat++;
      this.invite();
      for (const p of this.pets.values()) p.step(this);
      live = true;
    }
    if (live) this.draw();
  }

  draw() {
    const g = this.g;
    g.clearRect(0, 0, this.w, HIGH);
    this.wallClock(g);
    if (!WALL) g.drawImage(bitmap(art.all.get("cookie"), "stand", false, 0, false), this.w - 9, HIGH - 7);
    for (const s of this.snacks) {
      g.drawImage(bitmap(art.all.get("cookie"), "stand", false, 0, false), Math.round(s.x) - 3, HIGH - 7 - Math.round(s.y));
    }
    const order = this.order();
    for (const p of order) p.draw(g, this.beat);
    this.words(order);
  }

  /** 名牌與說話的泡泡。擠在一起時只留最重要的，下面的表格看得到每個人。 */
  words(order) {
    const width = this.w * this.s;
    const middle = (p) => (p.x + p.w / 2) * this.s;
    const placed = (list, x, w, gap) => {
      const clash = list.some(([a, b]) => x < b + gap && x + w > a - gap);
      if (!clash) list.push([x, x + w]);
      return !clash;
    };
    const tags = [];
    for (const p of order.reverse()) {
      if (!p.tag.textContent) continue;
      p.wide ??= p.tag.offsetWidth;
      // 兩端是框角，名牌不要壓在上面
      const x = Math.max(30, Math.min(width - p.wide - 30, middle(p) - p.wide / 2));
      p.tag.className = p.y <= 0 && placed(tags, x, p.wide, 6) ? "" : "off";
      p.tag.style.transform = `translateX(${Math.round(x)}px)`;
    }
    const bubbles = [];
    for (const p of order.filter((q) => q.bubble).sort((q, r) => r.saidAt - q.saidAt)) {
      const w = p.bubble.offsetWidth;
      const x = Math.max(6, Math.min(width - w - 6, middle(p) - w / 2));
      p.bubble.style.visibility = placed(bubbles, x, w, 12) ? "" : "hidden";
      p.bubble.style.left = `${Math.round(x)}px`;
      p.bubble.style.bottom = `${Math.round((HIGH - p.top + 4) * this.s)}px`;
      p.bubble.style.setProperty("--tip", `${Math.round(Math.max(6, Math.min(w - 10, middle(p) - x)))}px`);
    }
  }

  wallClock(g) {
    const d = new Date(now() * 1000);
    const [cx, cy, r] = [16, 14, 9];
    for (let y = -r; y <= r; y++) {
      for (let x = -r; x <= r; x++) {
        const q = x * x + y * y;
        if (q > r * r + 4) continue;
        g.fillStyle = q > (r - 1) ** 2 ? "#4a565b" : "#fdfdfb";
        g.fillRect(cx + x, cy + y, 1, 1);
      }
    }
    g.fillStyle = "#9aa6a9";
    for (const [x, y] of [[0, -7], [7, 0], [0, 7], [-7, 0]]) g.fillRect(cx + x, cy + y, 1, 1);
    const hand = (turn, len, color) => {
      g.fillStyle = color;
      for (let i = 0; i <= len; i++) {
        g.fillRect(Math.round(cx + Math.sin(turn * 2 * Math.PI) * i), Math.round(cy - Math.cos(turn * 2 * Math.PI) * i), 1, 1);
      }
    };
    hand((d.getHours() % 12) / 12 + d.getMinutes() / 720, 4, "#23282b");
    hand(d.getMinutes() / 60, 6, "#23282b");
    if (!calm.matches) hand(d.getSeconds() / 60, 6, "#c3302a");
  }
}

// ------------------------------------------------------------------ 白板

/** 讓容器裡的元素和資料一一對應，留著的元素不重建。 */
function sync(parent, items, key, make, update) {
  const old = new Map([...parent.children].map((c) => [c.dataset.key, c]));
  items.forEach((item, i) => {
    const k = String(key(item));
    const node = old.get(k) || make(item);
    old.delete(k);
    node.dataset.key = k;
    update(node, item);
    if (parent.children[i] !== node) parent.insertBefore(node, parent.children[i] || null);
  });
  for (const node of old.values()) node.remove();
}

const rows = new Map();

function personRow() {
  const img = el("img", { alt: "" });
  const [b, small, brief] = [el("b"), el("small"), el("small", { className: "brief" })];
  const button = el("button", { type: "button" }, el("span", { className: "box" }, img), el("span", {}, b, small, brief));
  const dot = el("div", { className: "magnet" }, el("img", { alt: "", width: 27, height: 27 }));
  const said = el("span", { className: "sr" });
  const spots = MOODS().map((_, i) => el("td", { className: "spot" }, ...(i ? [] : [dot, said])));
  const [text, can] = [el("span"), el("small")];
  const doing = el("td", { className: "doing wide" }, text, can);
  // 手機上只留圓點和時段
  const [dots, left, hours] = [el("div", { className: "dots" }), el("em"), el("span")];
  const gift = el("td", { className: "gift" }, dots, el("small", {}, left, hours));
  const tr = el("tr", {}, el("td", {}, el("div", { className: "who" }, button)), ...spots, doing, gift);
  button.addEventListener("click", () => { const p = scene.pets.get(tr.dataset.key); if (p) pat(p); });
  return Object.assign(tr, { img, b, small, brief, button, dot, said, text, can, dots, left, hours, gift });
}

function fillPerson(tr, m, me) {
  const s = species(m.pet.species);
  const at = seat(m);
  tr.className = [m.id === me ? "me" : "", at === 3 ? "away" : ""].join(" ").trim();
  const src = portrait(m.pet);
  if (tr.img.getAttribute("src") !== src) {
    tr.img.src = src;
    tr.img.width = s.frames.stand[0].length * 2;
  }
  set(tr.b, m.name);
  set(tr.small, m.pet.name || s.name);
  set(tr.brief, m.doing);
  const name = m.pet.name || s.name;
  tr.button.title = m.pats ? tf("摸摸{}（被摸過 {} 次）", name, m.pats) : tf("摸摸{}", name);
  tr.dot.firstChild.src = magnet(art.scarves[m.pet.scarf % art.scarves.length]);
  // 每一格多 1px 的格線
  tr.dot.style.transform = `translateX(calc(${at} * (100% + 1px)))`;
  set(tr.said, MOODS()[at][1]);
  set(tr.text, m.doing);
  tr.text.title = m.doing;
  set(tr.can, m.skills.length ? tf("可借用 {}", list(m.skills)) : "");
  const d = m.donate;
  // 件數不多時畫成圓點，實心的是還剩下的
  const count = d.on && d.per_week <= 10 ? Math.max(d.per_week, d.left) : 0;
  tr.gift.className = `gift${count ? " count" : ""}${d.on && !d.open ? " shut" : ""}`;
  sync(tr.dots, [...Array(count).keys()], (i) => i, () => el("img", { alt: "", width: 9, height: 9 }), (n, i) => {
    n.src = magnet(i < d.left ? [36, 86, 166] : null);
  });
  set(tr.left, d.on ? tf("剩 {} 件，", d.left) : "");
  set(tr.hours, !d.on ? "" : d.from === d.to ? t("全天") : tf("{}–{} 點", d.from, d.to));
}

function people(s) {
  const box = $("people");
  const halves = innerWidth >= 1240 && s.members.length > 5 ? 2 : 1;
  box.classList.toggle("two", halves === 2);
  while (box.children.length > halves) box.lastChild.remove();
  while (box.children.length < halves) {
    // 中文沒有空格，窄的時候從中間折行
    const parts = (text) => (!ZH ? [text] : [text.slice(0, 2), el("wbr"), text.slice(2)]);
    const th = (text, cls) => el("th", { scope: "col", className: cls || "" }, ...parts(text));
    const spot = ([, text]) => el("th", { scope: "col", className: "spot" }, el("span", {}, text));
    box.append(el("table", {},
      el("thead", {}, el("tr", {}, th(t("姓名"), "w-who"), ...MOODS().map(([id, name]) => spot([id, name[0].toUpperCase() + name.slice(1)])), th(t("正在做"), "wide"), th(t("捐出用量"), "w-gift"))),
      el("tbody")));
  }
  const each = Math.ceil(s.members.length / halves);
  [...box.children].forEach((t, i) => {
    const part = s.members.slice(i * each, (i + 1) * each);
    // 印好的格子不會因為少一個人就消失
    const list = part.concat(Array(each - part.length).fill(null));
    sync(t.tBodies[0], list, (m) => (m ? m.id : "blank"), (m) => {
      if (!m) return el("tr", {}, ...Array(7).fill(0).map((_, k) => el("td", { className: k === 5 ? "wide" : "" })));
      if (!rows.has(m.id)) rows.set(m.id, personRow());
      return rows.get(m.id);
    }, (tr, m) => m && fillPerson(tr, m, s.me));
  });
  for (const id of rows.keys()) if (!s.members.some((m) => m.id === id)) rows.delete(id);
}

const entries = new Map();
let allDone = false;

function entry(j) {
  const [no, name, line, duo, more] = [
    el("span", { className: "no" }), el("span", { className: "title" }), el("span", { className: "line" }),
    el("span", { className: "duo" }), el("dl"),
  ];
  const summary = el("summary", {}, no, ...(WALL ? [duo] : [name]), line);
  const li = el("li", {}, el("details", {}, summary, more));
  if (WALL) summary.tabIndex = -1;
  return Object.assign(li, { no, name, line, duo, more, stage: j.stage });
}

function whom(j) {
  if (!j.to) return j.by ? tf("{}（捐贈池）", j.by) : t("捐贈池");
  return j.by || j.to;
}

function fillEntry(li, j) {
  set(li.no, `#${j.id}`);
  const [text, tone] = LABELS()[j.label] || ["", ""];
  const mode = j.mode === "ask" ? t("唯讀") : t("改檔");
  const time = j.stage === "running" ? span(now() - (j.started ?? now())) : j.stage === "done" ? ago(j.ended ?? now()) : "";
  if (WALL) {
    const face = (id) => {
      const m = state.members.find((x) => x.id === id);
      return m ? el("img", { alt: "", src: portrait(m.pet), width: species(m.pet.species).frames.stand[0].length * 3 }) : "";
    };
    const key = `${j.from}${j.by}`;
    if (li.duo.dataset.k !== key) {
      li.duo.dataset.k = key;
      li.duo.replaceChildren(...[face(j.from), face(j.by)].filter(Boolean));
    }
    li.line.replaceChildren(text ? el("span", { className: `tone-${tone}` }, text) : mode);
    return;
  }
  set(li.name, j.title);
  const to = whom(j);
  const comma = t("，");
  // 英文名字和中文之間留空白，中文名字不用
  const from = !ZH || /[!-~]$/.test(j.from) ? `${j.from} ` : j.from;
  const parts = [tf("{}派給{}", from, !ZH || /^[!-~]/.test(to) ? ` ${to}` : to) + comma + mode + (time && comma + time)];
  if (text) parts.push(comma, el("span", { className: `tone-${tone}` }, text));
  const say = parts.map((p) => p.textContent ?? p).join("");
  if (li.line.textContent !== say) li.line.replaceChildren(...parts);
  const facts = [
    [t("專案"), j.repo], [t("附上"), list(j.skills)], [t("接續"), j.after && tf("#{} 完成後", j.after)],
    [t("派出"), `${day(j.created)} ${clock(j.created)}`],
    [t("花了"), j.started && j.ended && span(j.ended - j.started)], [t("備註"), j.note],
  ].filter((f) => f[1]);
  const all = facts.map((f) => f.join("")).join();
  if (li.more.dataset.k !== all) {
    li.more.dataset.k = all;
    li.more.replaceChildren(...facts.flatMap(([k, v]) => [el("dt", {}, k), el("dd", {}, String(v))]));
  }
}

function kanban(s) {
  const box = $("kanban");
  if (!box.children.length) {
    for (const [id, name] of STAGES()) {
      const list = el("ol");
      const more = el("button", { type: "button", className: "more", hidden: true });
      more.addEventListener("click", () => { allDone = !allDone; kanban(state); });
      const part = el("section", {}, el("h2", {}, name, el("span")), list, el("p", { className: "none" }, t("沒有")), more);
      box.append(Object.assign(part, { stage: id, list, more }));
    }
  }
  // 記住原本的位置，換欄時從那裡滑過去
  const was = new Map([...entries].map(([id, li]) => [id, li.isConnected ? li.getBoundingClientRect() : null]));
  for (const part of box.children) {
    const jobs = s.jobs.filter((j) => j.stage === part.stage);
    jobs.sort((a, b) => (part.stage === "done" ? (b.ended ?? b.id) - (a.ended ?? a.id) : a.id - b.id));
    set(part.querySelector("h2 span"), String(jobs.length));
    part.querySelector(".none").hidden = jobs.length > 0;
    const most = WALL ? 7 : part.stage === "done" && !allDone ? 6 : Infinity;
    sync(part.list, jobs.slice(0, most), (j) => j.id, (j) => {
      if (!entries.has(j.id)) entries.set(j.id, entry(j));
      return entries.get(j.id);
    }, fillEntry);
    const hidden = jobs.length - most;
    part.more.hidden = WALL ? hidden <= 0 : part.stage !== "done" || jobs.length <= 6;
    set(part.more, hidden > 0 ? tf("還有 {} 件", hidden) : t("收起來"));
  }
  for (const j of s.jobs) {
    const li = entries.get(j.id);
    if (!li || li.stage === j.stage) continue;
    li.stage = j.stage;
    const from = was.get(j.id);
    if (from && li.isConnected && !calm.matches) {
      const to = li.getBoundingClientRect();
      li.animate([{ transform: `translate(${from.left - to.left}px, ${from.top - to.top}px)` }, { transform: "none" }], { duration: 420, easing: "steps(9)" });
    }
  }
  for (const id of entries.keys()) if (!s.jobs.some((j) => j.id === id)) entries.delete(id);
}

function usage(s) {
  const box = $("usage");
  const [mine, team] = [s.usage, s.team];
  box.hidden = !mine && !team;
  if (box.hidden) return;
  const parts = [el("h2", {}, t("Cursor 用量"))];
  if (mine) {
    const left = mine.limit ? Math.max(0, 1 - mine.used / mine.limit) : null;
    const text = mine.limit ? tf("我還剩 {}", money(Math.max(0, mine.limit - mine.used))) : tf("我用了 {}", money(mine.used));
    const cells = left === null ? [] : [...Array(20).keys()].map((i) => el("i", { className: i < Math.round(left * 20) ? "on" : "" }));
    parts.push(el("p", {}, el("span", { className: "big" }, text),
      cells.length ? el("span", { className: `bar${left < 0.2 ? " low" : ""}`, ariaHidden: "true" }, ...cells) : "",
      el("small", {}, mine.limit ? tf("用了 {}，上限 {}", money(mine.used), money(mine.limit)) : "")));
  }
  if (team) parts.push(el("p", {}, tf("全部門用了 {}", money(team.used))));
  const at = clock((mine || team).at);
  parts.push(el("small", {}, mine ? tf("{} 更新。個人用量只有你看得到", at) : tf("{} 更新", at)));
  const key = parts.map((p) => p.textContent).join();
  if (box.dataset.k !== key) {
    box.dataset.k = key;
    box.replaceChildren(...parts);
  }
}

function machine(s) {
  const m = s.machine;
  const gb = (mb) => (mb / 1024).toFixed(mb < 10240 ? 1 : 0);
  $("facts").replaceChildren(
    el("p", {}, el("b", {}, tf("部門電腦正在跑 {} 件，最多同時 {} 件", m.running, m.slots)), tf("　CPU {}%　記憶體 {}／{} GB", m.cpu, gb(m.mem), gb(m.mem_total))),
    el("p", { className: "hint" }, t("這一頁只能看。要派工、核准或聊天，請在終端機執行 colla。")));
  const g = $("rack").getContext("2d");
  g.clearRect(0, 0, 16, 14);
  g.drawImage(bitmap(art.all.get("server"), "stand", false, 0, false), 0, 0);
  // 亮起的燈就是正在執行的件數
  for (let i = 0; i < 4; i++) {
    g.fillStyle = i < Math.ceil((4 * m.running) / Math.max(1, m.slots)) ? "#62e08a" : "#2b3337";
    g.fillRect(12, 2 + i * 2, 2, 1);
  }
}

function header(s) {
  const title = tf("{}工作動態", s.dept);
  set($("title"), title);
  const wait = s.jobs.filter((j) => j.stage === "approval" && j.to === s.me);
  const [one, more] = [wait[0], wait.length - 1];
  set($("mine"), !one ? "" : more ? tf("{} 的 #{} 在等你同意，還有 {} 件", one.from, one.id, more) : tf("{} 的 #{} 在等你同意", one.from, one.id));
  document.title = (wait.length ? tf("（{}）", wait.length) : "") + title;
}

function tick() {
  const d = new Date(now() * 1000);
  const week = !ZH ? ` ${d.toLocaleDateString("en", { weekday: "short" })} ` : `（${"日一二三四五六"[d.getDay()]}）`;
  set($("date"), `${d.getMonth() + 1}/${d.getDate()}${week}${two(d.getHours())}:${two(d.getMinutes())}`);
  if (state) for (const j of state.jobs) { const li = entries.get(j.id); if (li) fillEntry(li, j); }
}

/** 磨石子地板。 */
function terrazzo() {
  const c = document.createElement("canvas");
  [c.width, c.height] = [96, 32];
  const g = c.getContext("2d");
  let seed = 7;
  const rnd = (n) => (seed = (seed * 16807) % 2147483647) % n;
  const tones = ["#9aa79f", "#b99a7c", "#6f7c78", "#efece1", "#c4bfae", "#8f8372"];
  for (let i = 0; i < 230; i++) {
    g.fillStyle = tones[rnd(tones.length)];
    g.fillRect(rnd(96), rnd(32), 1 + rnd(2), 1 + (rnd(3) === 0));
  }
  // 隔開每一塊的銅條
  g.fillStyle = "#a98b52";
  g.fillRect(95, 0, 1, 32);
  const f = $("floor");
  f.style.backgroundImage = `url(${c.toDataURL()})`;
  f.style.backgroundSize = "288px 96px";
}

// ------------------------------------------------------------------ 資料

let state = null;
let scene = null;

function pat(p) {
  p.react("pat");
  p.says(p.sprite.say[Math.floor(Math.random() * p.sprite.say.length)]);
  poke(p.id, "pat");
}

const lately = new Map();
function poke(to, kind) {
  if (WALL) return;
  // 自己送出的已經演過了，等一下收到通知時略過
  lately.set(to + kind, performance.now());
  fetch("/poke", {
    method: "POST",
    headers: { "content-type": "application/json", "x-colla": "1" },
    body: JSON.stringify({ to, poke: kind }),
  }).catch(() => {});
}

function poked(p) {
  const pet = scene.pets.get(p.to);
  if (!pet || performance.now() - (lately.get(p.to + p.poke) ?? -9999) < 3000) return;
  const from = p.from && p.from !== p.to ? scene.pets.get(p.from) : null;
  if (from && from.mood !== "sleep" && !from.busy) scene.visit(p.from, p.to, p.poke === "snack" ? "cookie" : "", p.poke);
  else pet.react(p.poke);
}

/** 新舊狀態的差別，用動物的動作表現出來。 */
function changes(old, s) {
  const say = (id, text) => { const p = scene.pets.get(id); if (p) p.says(text); };
  for (const j of s.jobs) {
    const o = old.jobs.find((x) => x.id === j.id);
    if (!o) {
      if (!WALL && now() - j.created < 60) say(j.from, tf("有人能幫忙嗎？#{}", j.id));
      continue;
    }
    if (o.stage === j.stage) continue;
    if (j.stage === "running" && j.by) {
      scene.visit(j.from, j.by, "box");
      if (!WALL) say(j.by, tf("我來做 #{}", j.id));
    } else if (j.stage === "done" && o.stage === "running" && j.by) {
      scene.visit(j.by, j.from, "note");
      if (!WALL) say(j.by, j.label === "failed" ? tf("#{} 沒有完成", j.id) : tf("#{} 好了", j.id));
    }
  }
}

function render() {
  if (!state) return;
  header(state);
  if (!WALL) { people(state); usage(state); }
  kanban(state);
  machine(state);
}

function receive(s) {
  const old = state;
  state = s;
  skew = s.now - Date.now() / 1000;
  scene.people(s.members);
  if (old) changes(old, s);
  render();
  tick();
}

function connect() {
  const src = new EventSource(WALL ? "/wall/events" : "/events");
  src.addEventListener("state", (e) => { set($("link"), ""); receive(JSON.parse(e.data, shown)); });
  src.addEventListener("poke", (e) => state && poked(JSON.parse(e.data)));
  src.onerror = () => {
    if (src.readyState !== EventSource.CLOSED) return set($("link"), t("斷線了，正在重新連線"));
    // 伺服器拒絕時瀏覽器不會自己重試，多半是登入過期
    fetch(location.pathname).then((r) => {
      if (r.status === 401) set($("link"), t("登入過期了，請在終端機執行 colla web"));
      else setTimeout(connect, 5000);
    }).catch(() => setTimeout(connect, 5000));
    set($("link"), t("斷線了，正在重新連線"));
  };
}

/** 語言與配色記在 cookie，伺服器下次就能直接給對的，不會閃一下。 */
function keep(name, value) {
  document.cookie = `colla_${name}=${value}; Path=/; Max-Age=31536000; SameSite=Lax`;
}

const THEMES = () => [["dark", t("黑底")], ["light", t("白底")], ["green", t("深綠")], ["blue", t("深藍")], ["gray", t("深灰")]];

function wear(id) {
  document.documentElement.dataset.theme = id;
  for (const b of document.querySelectorAll("#pick [data-wear]")) b.ariaPressed = String(b.dataset.wear === id);
}

function choices() {
  const one = (text, on, act) => {
    const b = el("button", { type: "button", ariaPressed: String(on) }, text);
    b.addEventListener("click", act);
    return b;
  };
  const langs = [["zh-TW", "中文"], ["en", "English"]].map(([id, name]) =>
    one(name, id === LANG, () => { keep("lang", id); location.reload(); }));
  const looks = THEMES().map(([id, name]) => {
    const b = one(name, false, () => { keep("theme", id); wear(id); });
    b.dataset.wear = id;
    return b;
  });
  $("pick").replaceChildren(el("span", {}, ...langs), el("span", {}, ...looks));
}

async function start() {
  fitType();
  terrazzo();
  if (!ZH) words = await (await fetch(`/lang/${LANG}.json`)).json();
  choices();
  wear(document.documentElement.dataset.theme);
  learn(await (await fetch("/sprites.json")).json());
  $("plant").getContext("2d").drawImage(bitmap(art.all.get("plant"), "stand", false, 0, false), 0, 0);
  // 先等字型載入，名牌的寬度才量得準
  await document.fonts.load("24px Pixel", "韌").catch(() => {});
  scene = new Scene();
  addEventListener("resize", () => {
    fitType();
    scene.resize();
    for (const p of scene.pets.values()) p.wide = undefined;
    render();
  });
  setInterval(tick, 15000);
  connect();
}

start();

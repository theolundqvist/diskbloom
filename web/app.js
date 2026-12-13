'use strict';

const $ = id => document.getElementById(id);
const compact = matchMedia('(max-width: 900px)');
const narrow = matchMedia('(max-width: 560px)');
function arrange() {
  const top = document.querySelector('.topbar');
  const foot = document.querySelector('footer');
  if (compact.matches) {
    top.insertBefore($('filters'), $('help'));
    foot.prepend($('status'));
    document.querySelector('main').prepend($('timeline'));
    $('shelf').append($('age-commands'));
  } else {
    top.insertBefore($('status'), $('help'));
    foot.append($('age-commands'), $('filters'));
    document.querySelector('.panel').prepend($('timeline'));
  }
}
arrange();
compact.addEventListener('change', arrange);

function timestamp(seconds) {
  const d = new Date(seconds * 1000);
  const pair = n => String(n).padStart(2, '0');
  return `${d.getFullYear()}-${pair(d.getMonth() + 1)}-${pair(d.getDate())} ${pair(d.getHours())}:${pair(d.getMinutes())}`;
}

function searchHint() {
  $('search').placeholder = narrow.matches ? 'Search' : 'Find in folder';
}
searchHint();
narrow.addEventListener('change', searchHint);
const reducedMotion = matchMedia('(prefers-reduced-motion: reduce)');
const palette = ['#67e6ca', '#8b9bfb', '#c292f3', '#f98eaf', '#fdb56c', '#f8d47b',
  '#67bbfc', '#8896b2', '#a2d986', '#e997dd', '#6ed3e3', '#f79782'];
const number = new Intl.NumberFormat();
const shortDate = new Intl.DateTimeFormat(undefined, { month: 'short', day: 'numeric', year: 'numeric' });
const longDate = new Intl.DateTimeFormat(undefined, { dateStyle: 'medium', timeStyle: 'medium' });
const limit = 150;
const maxSelection = 500;
let query = { id: 0, depth: 4, sort: 'size', offset: 0, search: '', limit };
const initialDays = new URLSearchParams(location.search).get('older_than') ?? history.state?.older_than;
const validDays = value => /^\d+$/.test(value) && Number(value) > 0 && Number(value) <= 0xffffffff;
if (validDays(initialDays)) query.older_than = Number(initialDays);
let view, renderedQuery, selected, activeRow, range, editor, pendingView, pollTimer, searchTimer, toastTimer;
let rows = new Map();

function el(tag, className, text) {
  const node = document.createElement(tag);
  if (className) node.className = className;
  if (text !== undefined) node.textContent = text;
  return node;
}

function setIcon(parent, name) {
  parent.querySelector('use').setAttribute('href', `#i-${name}`);
}

function icon(name) {
  const svg = document.createElementNS('http://www.w3.org/2000/svg', 'svg');
  svg.classList.add('icon');
  svg.setAttribute('aria-hidden', 'true');
  svg.append(document.createElementNS(svg.namespaceURI, 'use'));
  setIcon(svg, name);
  return svg;
}

function count(n, label) {
  return `${number.format(n)} ${label}${n === 1 ? '' : 's'}`;
}

function size(bytes) {
  const units = ['B', 'KB', 'MB', 'GB', 'TB', 'PB', 'EB'];
  let value = bytes, unit = 0;
  while (value >= 999.5 && unit < units.length - 1) {
    value /= 1000;
    unit++;
  }
  return `${Number(value.toPrecision(3))} ${units[unit]}`;
}

function percent(part, whole) {
  if (!whole || !part) return '0%';
  if (part === whole) return '100%';
  const n = part * 100 / whole;
  return n < .1 ? '<0.1%' : n > 99.9 ? '>99.9%' : `${n.toFixed(1)}%`;
}

function date(entry, format = shortDate) {
  return entry.modified ? format.format(entry.modified * 1000) : 'Unknown';
}

function relative(entry) {
  return entry.path.slice(view.current.path === '/' ? 1 : view.current.path.length + 1);
}

function filtered(data = view) {
  return data.matched_bytes != null;
}

function ageLabel() {
  return `Older than ${query.older_than}d`;
}

function mapBytes(data = view) {
  return data.matched_bytes ?? data.current.bytes;
}

function mapName() {
  return filtered() ? 'matches' : view.current.name;
}

function announce(message) {
  const toast = $('toast');
  toast.textContent = message;
  toast.hidden = false;
  toast.showPopover?.();
  clearTimeout(toastTimer);
  toastTimer = setTimeout(() => {
    toast.hidePopover?.();
    toast.hidden = true;
  }, 2250);
}

let restarting = false;
function restart() {
  if (restarting) return;
  restarting = true;
  stopLoading();
  cancelDelete();
  location.reload();
}

async function api(route, args, { signal, post, revision, preview, clear, epoch = view?.epoch } = {}) {
  const headers = { 'X-Diskbloom': '1' };
  if (epoch) headers['X-Diskbloom-Epoch'] = epoch;
  if (revision || preview) {
    headers['X-Diskbloom-Writer'] = writer;
    headers['X-Diskbloom-Revision'] = String(revision || preview);
    if (revision && !clear) headers['X-Diskbloom-Preserve-Pending'] = '1';
  }
  if (post) headers['X-Diskbloom-Key'] = deleteKey;
  const response = await fetch(`/api/${route}?${new URLSearchParams(args)}`, {
    method: post ? 'POST' : 'GET', headers, cache: 'no-store', signal,
    keepalive: !!revision || route === 'delete' || route === 'ack' || route === 'cancel-timeline',
  });
  if (!response.ok) {
    const error = new Error(await response.text());
    error.status = response.status;
    throw error;
  }
  return response.json();
}

// Omitted entries are not free space: all rings use the same byte scale.
const map = (() => {
  const canvas = $('chart');
  const tip = $('hover');
  const ctx = canvas.getContext('2d');
  const turn = 2 * Math.PI;
  const background = [13, 16, 25];
  const colors = palette.map(hex => hex.match(/\w\w/g).map(v => parseInt(v, 16)));
  const mix = (a, b, t) => a + (b - a) * t;
  const clamp = (v, max) => Math.min(max, Math.max(0, v));
  const rgb = (a, b, t) => `rgb(${mix(a[0], b[0], t) | 0},${mix(a[1], b[1], t) | 0},${mix(a[2], b[2], t) | 0})`;
  let scene, animation, focus, frame, width, height, radius, gap;
  let pointer, hovered, tipWidth, tipHeight, wave;

  function layout(data) {
    const arcs = new Map(), branches = new Map();
    const bytes = mapBytes(data);
    const scale = bytes ? turn / bytes : 0;
    let levels = 0;
    function ring(entries, parent, depth, start, end) {
      for (let i = 0; i < entries.length && start < end; i++) {
        const item = entries[i];
        if (!item.bytes) continue;
        const index = parent ? parent.index : i % palette.length;
        const strength = 1 / (1 + depth * .265);
        const tint = colors[index].map((c, channel) => mix(background[channel], c, strength));
        const arc = {
          item, parent, depth, index, tint, start,
          top: parent ? parent.top : item,
          end: Math.min(end, start + item.bytes * scale),
          base: rgb(tint, tint, 0),
          faded: rgb(tint, background, .36),
          sibling: rgb(tint, background, .1),
          ancestor: rgb(background, colors[index], .98 - depth * .06),
          lit: rgb(colors[index], [239, 242, 250], .23),
        };
        arcs.set(item.id, arc);
        if (!parent && !filtered(data)) branches.set(item.name, arc);
        levels = Math.max(levels, depth + 1);
        if (item.children.length) ring(item.children, arc, depth + 1, start, arc.end);
        start = arc.end;
      }
    }
    ring(data.chart, null, 0, 0, turn);
    const hub = Math.min(radius * .49, Math.max(44, radius * .315));
    const bounds = [hub];
    for (let i = 1; i <= levels; i++) bounds.push(mix(hub, radius, i / levels));
    for (const arc of arcs.values()) {
      arc.inner = bounds[arc.depth];
      arc.outer = bounds[arc.depth + 1];
    }
    return { id: data.current.id, arcs, branches, hub, bounds };
  }

  // Project new and departing rings into one another's coordinate systems.
  // Matching nodes animate by ID even when several levels were skipped.
  function project(arc, target, into, outOf) {
    let { start, end, depth } = arc;
    if (into) {
      const scale = (into.end - into.start) / turn;
      start = into.start + start * scale;
      end = into.start + end * scale;
      depth += into.depth + 1;
    } else if (outOf) {
      const scale = turn / (outOf.end - outOf.start);
      start = clamp((start - outOf.start) * scale, turn);
      end = clamp((end - outOf.start) * scale, turn);
      depth -= outOf.depth + 1;
    }
    const inner = target.bounds[clamp(depth, target.bounds.length - 1)];
    return { start, end, inner, outer: inner, tint: arc.tint };
  }

  function transition(before, after) {
    const into = before.arcs.get(after.id), outOf = after.arcs.get(before.id);
    const steps = [];
    for (const a of before.arcs.values()) {
      if (!after.arcs.has(a.item.id)) steps.push([a, project(a, after, outOf, into)]);
    }
    for (const b of after.arcs.values()) {
      const a = before.arcs.get(b.item.id) || project(b, before, into, outOf);
      if (a.start !== b.start || a.end !== b.end || a.inner !== b.inner || a.outer !== b.outer || a.index !== b.index) {
        steps.push([a, b]);
      }
    }
    if (!steps.length) return null;
    const moving = new Set(steps.map(([, b]) => b.item?.id));
    for (const b of after.arcs.values()) if (!moving.has(b.item.id)) steps.push([b, b]);
    return { start: performance.now(), duration: before.id === after.id ? 280 : 475, steps, fromHub: before.hub };
  }

  function segment(start, end, inner, outer, fill, active, glow) {
    const span = end - start;
    if (span * outer < .25 || outer - inner < .4) return;
    const inset = Math.min(gap, (outer - inner) * .125);
    const r1 = inner + inset, r2 = outer - inset;
    const a = Math.min(span * .14, inset / r1);
    const b = Math.min(span * .14, inset / r2);
    ctx.beginPath();
    ctx.arc(0, 0, r2, start + b, end - b);
    ctx.arc(0, 0, r1, end - a, start + a, true);
    ctx.closePath();
    ctx.fillStyle = fill;
    ctx.fill();
    if (active) {
      ctx.save();
      ctx.clip();
      ctx.strokeStyle = '#eff2fa';
      ctx.lineWidth = Math.min(inset * 2.7, span * r1 * .32);
      ctx.stroke();
      ctx.restore();
    }
    if (glow) {
      ctx.fillStyle = glow;
      ctx.fill();
    }
  }

  function schedule() {
    if (!frame) frame = requestAnimationFrame(paint);
  }

  function setHub(r) {
    $('hub').style.setProperty('--diameter', `${r * 2}px`);
  }

  const titles = { review: 'Selected', drain: 'Deleting', cancel: 'Kept' };
  const durations = { pick: 560, undo: 560, cancel: 570, release: 760 };
  const label = el('span'), metric = el('strong'), hint = el('small', '', 'Esc cancel');
  const coral = [255, 153, 113], rose = [187, 64, 93];

  function clock(text) {
    metric.textContent = text;
    hint.hidden = compact.matches || !text;
  }

  function clearWave() {
    if (!wave) return;
    clearTimeout(wave.timer);
    wave = null;
    label.remove();
    metric.remove();
    hint.remove();
    $('hub-name').hidden = $('hub-size').hidden = $('hub-up').hidden = false;
    schedule();
  }

  function markWave() {
    const ids = new Set(wave.entries.map(entry => entry.id));
    const coversView = set => set.has(scene.id) || view.ancestors.some(entry => set.has(entry.id));
    const all = coversView(ids) && !(wave.excluded && coversView(wave.excluded));
    const parents = filtered() && new Set(wave.entries.filter(entry => entry.dir).map(entry => entry.path));
    wave.inner = radius;
    wave.outer = 0;
    for (const arc of scene.arcs.values()) {
      arc.marked = (arc.parent ? arc.parent.marked : all || (parents && contains(arc.item, parents))) || ids.has(arc.item.id);
      if (wave.excluded?.has(arc.item.id)) arc.marked = false;
      if (arc.marked) {
        wave.inner = Math.min(wave.inner, arc.inner);
        wave.outer = Math.max(wave.outer, arc.outer);
      }
    }
    if (wave.phase === 'release') planRelease(all);
  }

  function planRelease(all) {
    if (filtered()) {
      // Only the refreshed index knows the matched bytes inside a removed mixed folder.
      for (const arc of scene.arcs.values()) {
        arc.toStart = arc.start;
        arc.toEnd = arc.end;
      }
      return;
    }
    // A collected descendant can be below the last visible ring.
    const losses = new Map();
    const prefix = view.current.path === '/' ? '/' : `${view.current.path}/`;
    let bytes = all ? 0 : view.current.bytes;
    for (const entry of wave.entries) {
      if (!entry.path.startsWith(prefix)) continue;
      bytes -= entry.bytes;
      let slash = entry.path.indexOf('/', prefix.length);
      for (let depth = 1; slash !== -1 && depth < scene.bounds.length; depth++) {
        const path = entry.path.slice(0, slash);
        losses.set(path, (losses.get(path) || 0) + entry.bytes);
        slash = entry.path.indexOf('/', slash + 1);
      }
    }
    $('hub-size').textContent = size(Math.max(0, bytes));
    const scale = bytes > 0 ? turn / bytes : 0;
    const cursor = [0];
    for (const arc of scene.arcs.values()) {
      const remaining = arc.marked ? 0 : Math.max(0, arc.item.bytes - (losses.get(arc.item.path) || 0));
      arc.toStart = cursor[arc.depth];
      arc.toEnd = Math.min(arc.parent?.toEnd ?? turn, arc.toStart + remaining * scale);
      cursor[arc.depth] = arc.toEnd;
      cursor[arc.depth + 1] = arc.toStart;
    }
  }

  function tide(phase, entries, { deadline = 0, excluded } = {}) {
    const picking = phase === 'pick' || phase === 'undo';
    if (picking && (reducedMotion.matches || wave?.phase === 'release')) return;
    clearWave();
    const locked = !picking && phase !== 'cancel';
    const duration = deadline ? deletion.duration : durations[phase];
    const start = deadline ? deadline - duration : performance.now();
    wave = { phase, entries, excluded, locked, start, duration };
    if (locked) {
      leave();
      focus = null;
      animation = null;
      setHub(scene.hub);
    } else wave.timer = setTimeout(clearWave, duration);
    if (titles[phase]) {
      $('hub-name').hidden = $('hub-size').hidden = $('hub-up').hidden = true;
      label.textContent = titles[phase];
      metric.style.color = phase === 'review' || phase === 'drain' ? 'var(--red)' : 'var(--mint)';
      metric.textContent = size(deletion?.review?.bytes ?? entries.reduce((sum, entry) => sum + entry.bytes, 0));
      hint.hidden = true;
      $('hub').append(label, metric, hint);
    }
    markWave();
    schedule();
  }

  function release(t) {
    const p = wave.progress = .5 - .5 * Math.cos(Math.PI * t);
    const fade = Math.max(0, 1 - t * 5), light = mix(.32, 1, clamp(t * 2, 1));
    if (fade || !wave.from) {
      for (const arc of (wave.source || scene).arcs.values()) {
        if (arc.marked ? !fade : wave.from) continue;
        ctx.globalAlpha = arc.marked ? fade : light;
        segment(mix(arc.start, arc.toStart, p), mix(arc.end, arc.toEnd, p),
          arc.inner, arc.outer, arc.marked ? '#45202a' : arc.base, false);
      }
    }
    if (wave.from) {
      for (const arc of scene.arcs.values()) {
        const a = wave.from.get(arc.item.path);
        ctx.globalAlpha = a ? light : p;
        if (a) {
          segment(mix(a.start, arc.start, p), mix(a.end, arc.end, p),
            mix(a.inner, arc.inner, p), mix(a.outer, arc.outer, p), rgb(a.tint, arc.tint, p), false);
        } else segment(arc.start, arc.end, arc.inner, arc.outer, arc.base, false);
      }
      if (t === 1) clearWave();
    }
    ctx.globalAlpha = 1;
  }

  function ripple(t) {
    const { phase, inner, outer } = wave;
    const drain = phase === 'drain';
    const cancel = phase === 'cancel';
    if (!wave.locked && t === 1) return;
    const ink = ctx.createRadialGradient(0, 0, inner, 0, 0, outer);
    const stop = (at, color) => ink.addColorStop(clamp(at, 1), color);
    if (phase === 'review' || (drain && reducedMotion.matches)) {
      stop(0, '#ff9971');
      stop(1, '#bb405d');
    } else if (drain || cancel) {
      const edge = cancel ? 1.12 - 2.2 * t : 1.08 - 1.04 * (.5 * t + .5 * t * t * (3 - 2 * t));
      stop(0, '#ff9971');
      stop(edge - .09, rgb(coral, rose, clamp(edge - .09, 1)));
      stop(edge, '#ffe6cb');
      stop(edge + .08, cancel ? '#ffe6cb00' : '#49232d');
      stop(1, cancel ? '#ffe6cb00' : '#331b27');
    } else {
      const edge = phase === 'pick' ? 1.6 * t - .15 : 1.15 - 1.6 * t;
      stop(edge - .24, '#ffffff00');
      stop(edge, '#ffffffad');
      stop(edge + .24, '#ffffff00');
    }
    return ink;
  }

  reducedMotion.addEventListener('change', () => { if (wave) schedule(); });

  function paint(now) {
    ctx.clearRect(-height / 2, -width / 2, height, width);
    if (animation) {
      const t = clamp((now - animation.start) / animation.duration, 1);
      if (t < 1) {
        const p = .5 - .5 * Math.cos(Math.PI * t);
        setHub(mix(animation.fromHub, scene.hub, p));
        for (const [a, b] of animation.steps) {
          segment(mix(a.start, b.start, p), mix(a.end, b.end, p),
            mix(a.inner, b.inner, p), mix(a.outer, b.outer, p), rgb(a.tint, b.tint, p), false);
        }
        frame = requestAnimationFrame(paint);
        return;
      }
      animation = null;
      setHub(scene.hub);
    }
    if (pointer) hover();
    frame = 0;
    let ink;
    if (wave && (wave.outer > wave.inner || wave.phase === 'release')) {
      const t = !wave.duration || reducedMotion.matches ? 1 : clamp((now - wave.start) / wave.duration, 1);
      if (t < 1) schedule();
      if (wave.phase === 'release') return release(t);
      ink = ripple(t);
    }
    for (const arc of scene.arcs.values()) {
      if (wave?.locked) {
        ctx.globalAlpha = arc.marked ? 1 : .32;
        segment(arc.start, arc.end, arc.inner, arc.outer, arc.marked ? ink : arc.base, false);
      } else {
        const active = arc === focus;
        const fill = !focus ? arc.base : active ? arc.lit : focus.top !== arc.top ? arc.faded :
          arc.start <= focus.start && arc.end >= focus.end ? arc.ancestor : arc.sibling;
        segment(arc.start, arc.end, arc.inner, arc.outer, fill, active, arc.marked && ink);
      }
    }
    ctx.globalAlpha = 1;
  }

  function update(animate, { resizing, newEpoch, navigate } = {}) {
    const before = scene;
    scene = layout(view);
    focus = null;
    if (wave?.phase === 'release') {
      if (navigate) {
        if (!wave.from) animate = false;
        clearWave();
      } else if (resizing && !wave.from) markWave();
      else if (!wave.from) {
        // A fresh epoch can reassign IDs while the same sweep is still on screen.
        wave.source = before;
        wave.from = new Map();
        for (const arc of before.arcs.values()) if (!arc.marked) wave.from.set(arc.item.path, arc);
      }
    } else if (wave) {
      if (newEpoch || (!wave.locked && before.id !== scene.id)) clearWave();
      else markWave();
    }
    animation = animate && before && !wave?.locked && !reducedMotion.matches ? transition(before, scene) : null;
    if (animation) hideTip();
    setHub(animation ? animation.fromHub : scene.hub);
    schedule();
  }

  function resize() {
    const rect = $('plot').getBoundingClientRect();
    width = rect.width;
    height = rect.height;
    const pixels = window.devicePixelRatio || 1;
    canvas.width = Math.round(width * pixels);
    canvas.height = Math.round(height * pixels);
    ctx.setTransform(0, -pixels, pixels, 0, canvas.width / 2, canvas.height / 2);
    radius = Math.max(25, Math.min(width, height) * .49);
    gap = Math.min(1.6, Math.max(.85, radius * .005));
    if (view) {
      const id = focus?.item.id;
      update(false, { resizing: true });
      focus = scene.arcs.get(id);
    }
  }

  function hit(point) {
    if (!scene || animation || (wave?.locked && wave.phase !== 'release')) return;
    const x = point.x - width / 2, y = point.y - height / 2;
    const r = Math.hypot(x, y);
    if (r < scene.hub || r > radius) return;
    const angle = (Math.atan2(y, x) + turn * 1.25) % turn;
    for (const arc of scene.arcs.values()) {
      if (wave?.phase === 'release') {
        const p = wave.progress || 0;
        if (!wave.from) {
          if (!arc.marked && r >= arc.inner && r < arc.outer &&
              angle >= mix(arc.start, arc.toStart, p) && angle < mix(arc.end, arc.toEnd, p)) return arc.item;
          continue;
        }
        const a = wave.from.get(arc.item.path);
        if (a) {
          if (r >= mix(a.inner, arc.inner, p) && r < mix(a.outer, arc.outer, p) &&
              angle >= mix(a.start, arc.start, p) && angle < mix(a.end, arc.end, p)) return arc.item;
          continue;
        }
      }
      if (r >= arc.inner && r < arc.outer && angle >= arc.start && angle < arc.end) return arc.item;
    }
  }

  function branch(item) {
    if (!scene || !item || item.id === scene.id) return;
    const exact = scene.arcs.get(item.id);
    if (exact || filtered()) return exact;
    const path = relative(item);
    const slash = path.indexOf('/');
    if (slash !== -1) return scene.branches.get(path.slice(0, slash));
  }

  function highlight(arc) {
    if (arc !== focus) {
      focus = arc;
      schedule();
    }
  }

  function localPoint(event) {
    const rect = canvas.getBoundingClientRect();
    return {
      x: (event.clientX - rect.left) * width / rect.width,
      y: (event.clientY - rect.top) * height / rect.height,
    };
  }

  function hideTip() {
    hovered = null;
    tip.hidden = true;
    canvas.style.cursor = '';
  }

  function leave() {
    pointer = null;
    hideTip();
  }

  function hover() {
    const point = localPoint(pointer);
    const entry = hit(point);
    if (!entry) {
      if (hovered) {
        hideTip();
        highlight(branch(selected));
      }
      return;
    }
    if (entry !== hovered) {
      hovered = entry;
      const arc = scene.arcs.get(entry.id);
      const parent = arc.parent?.item;
      canvas.style.cursor = 'pointer';
      tip.style.setProperty('--accent', palette[arc.index]);
      $('hover-name').textContent = entry.name;
      $('hover-stats').textContent = `${size(entry.bytes)} · ${percent(entry.bytes, parent?.bytes ?? mapBytes())} of ${parent?.name ?? mapName()}`;
      tip.hidden = false;
      tipWidth = tip.offsetWidth;
      tipHeight = tip.offsetHeight;
      select(entry);
    }
    const x = point.x + 16 + tipWidth <= width ? point.x + 16 : point.x - tipWidth - 16;
    const y = point.y + 16 + tipHeight <= height ? point.y + 16 : point.y - tipHeight - 16;
    tip.style.transform = `translate(${Math.max(0, Math.round(x))}px, ${Math.max(0, Math.round(y))}px)`;
  }

  canvas.addEventListener('pointermove', event => {
    if (range || event.pointerType === 'touch') return;
    pointer = event;
    if (!animation) hover();
  });
  canvas.addEventListener('pointerleave', leave);
  canvas.addEventListener('pointercancel', leave);
  window.addEventListener('blur', leave);
  window.addEventListener('keydown', leave);
  canvas.addEventListener('click', event => activate(hit(localPoint(event)), event.shiftKey));
  canvas.addEventListener('contextmenu', event => {
    const entry = hit(localPoint(event));
    if (entry) {
      event.preventDefault();
      select(entry);
      details(entry);
    }
  });
  resize();
  new ResizeObserver(resize).observe($('plot'));
  function byPath(path) {
    for (const arc of scene.arcs.values()) if (arc.item.path === path) return arc.item;
  }

  function clearPick() {
    if (wave?.phase === 'pick' || wave?.phase === 'undo') clearWave();
  }

  return { update, highlight, branch, tide, clock, clearPick, byPath, focused: () => !!focus, empty: () => !scene.arcs.size };
})();

function accent(entry) {
  return palette[map.branch(entry)?.index ?? (entry.id === view.current.id ? 0 : 7)];
}

function renderFolder() {
  const { current, ancestors } = view;
  $('plot').classList.add('ready');
  $('hub').hidden = false;
  $('hub').title = ancestors.length ? `Up to ${ancestors.at(-1).name}` : `Scan details for ${current.path}`;
  $('hub-up').querySelector('span').textContent = ancestors.length ? '↑ Up' : 'Home';
  $('up').disabled = !ancestors.length;
  breadcrumbs();
}

function breadcrumbs() {
  if (!view) return;
  const { current, ancestors } = view;
  const nav = $('breadcrumbs');
  nav.replaceChildren();
  for (const dir of [...ancestors, current]) {
    const button = el('button');
    if (dir.id !== 0) nav.append(icon('right'));
    button.append(el('span', 'truncate', dir.name));
    button.title = dir.path;
    button.onclick = () => dir.id === current.id ? details(current) : go(dir);
    if (dir.id === current.id) button.setAttribute('aria-current', 'location');
    nav.append(button);
  }
  if (!ancestors.length || nav.scrollWidth <= nav.clientWidth) return;
  const more = el('label', 'picker', '…');
  const menu = el('select');
  menu.setAttribute('aria-label', 'Jump to an ancestor');
  menu.append(new Option('Jump to…', ''));
  menu.options[0].disabled = true;
  menu.onchange = () => go(ancestors[menu.selectedIndex - 1]);
  more.append(menu);
  nav.prepend(more);
  for (const [i, dir] of ancestors.entries()) {
    more.nextElementSibling.remove();
    menu.append(new Option(dir.path, dir.id));
    if (i === ancestors.length - 1 || nav.scrollWidth <= nav.clientWidth) break;
    more.nextElementSibling.remove();
  }
  menu.selectedIndex = 0;
}
new ResizeObserver(breadcrumbs).observe($('breadcrumbs'));

function renderInspector(entry, arc) {
  const root = view.current;
  const color = accent(entry);
  $('inspector').hidden = false;
  $('inspector').style.setProperty('--accent', color);
  $('inspect').title = `${entry.path} · View details (I)`;
  if (entry.id === root.id) $('detail-name').textContent = entry.name;
  else $('detail-name').replaceChildren(el('span', 'current-folder', `${root.name} / `), relative(entry).split('/').join(' / '));
  const [amount, unit] = size(entry.bytes).split(' ');
  $('detail-size').replaceChildren(amount, ' ', el('small', '', unit));
  $('detail-size').title = count(entry.bytes, 'byte');
  $('share').replaceChildren(el('strong', '', percent(entry.bytes, mapBytes())), ` of ${mapName()}`);
  $('share').title = $('share').textContent;
  const meta = $('metadata');
  meta.replaceChildren();
  if (entry.dir) {
    meta.append(el('span', '', count(entry.files, 'file')), el('span', '', count(entry.dirs, 'folder')));
  } else {
    meta.append(el('span', '', 'File'), el('span', '', count(entry.bytes, 'byte')));
  }
  const parent = arc?.item.id === entry.id && arc.parent?.item;
  if (entry.errors) meta.append(el('span', 'warning', count(entry.errors, 'read error')));
  else if (parent) meta.append(el('span', '', `${percent(entry.bytes, parent.bytes)} of ${parent.name}`));
  const edited = el('div', 'edited', 'Last edited');
  edited.append(el('time', '', entry.modified ? timestamp(entry.modified) : 'Unknown'));
  meta.append(edited);
  meta.title = `Last edited: ${date(entry, longDate)}`;
  updateCollectButton($('collect'), entry);

  const caption = $('caption');
  caption.style.setProperty('--accent', color);
  if (map.empty()) {
    caption.textContent = view.scanning ? 'Scanning this folder…' : root.errors ? 'Some items could not be read' :
      !root.files && !root.dirs ? 'This folder is empty' : mapBytes() ? 'Small items are shown in the list' : 'No allocated space to map';
    return;
  }
  const button = el('button');
  button.title = entry.path;
  button.onclick = () => details(entry);
  const path = el('span', 'truncate');
  if (entry.id !== root.id) {
    const nested = relative(entry).split('/');
    nested.pop();
    path.append(el('span', 'trail', [root.name, ...nested].join(' / ')));
  }
  path.append(entry.name);
  button.append(path);
  caption.replaceChildren(button);
}

function select(entry, emphasize = true) {
  const arc = map.branch(entry);
  map.highlight(emphasize ? arc : null);
  if (!entry) {
    selected = null;
    $('inspector').hidden = true;
    $('caption').textContent = filtered() ? 'No matches' : '';
    return;
  }
  if (selected === entry) return;
  selected = entry;
  const nextRow = rows.get(entry.id) || rows.get(arc?.top.id);
  const tabStop = nextRow || rows.values().next().value;
  if (activeRow !== tabStop) {
    if (activeRow) {
      activeRow.classList.remove('active');
      activeRow.querySelector('.entry').tabIndex = -1;
      activeRow.querySelector('.collect').tabIndex = -1;
    }
    if (tabStop) {
      tabStop.querySelector('.entry').tabIndex = 0;
      tabStop.querySelector('.collect').tabIndex = 0;
    }
    activeRow = tabStop;
  }
  activeRow?.classList.toggle('active', !!nextRow);
  if (range && !range.review && activeRow) paintRange(renderedQuery.offset + Number(activeRow.dataset.index));
  if (!editor) renderInspector(entry, arc);
}

function renderList() {
  const { current, total, items } = view;
  const { offset, search } = query;
  const sort = query.sort.replace('-', '');
  const searching = search || filtered();
  const matches = `${number.format(total)} ${total === 1 ? 'match' : 'matches'}`;
  const prefix = filtered() ? `${ageLabel()} · ` : '';
  if (editor) $('heading').textContent = `${matches} · ${size(mapBytes())}`;
  else if (searching) $('heading').replaceChildren(prefix + matches, el('span', 'current-folder', ` in ${current.name}`));
  else $('heading').textContent = `Contents of ${current.name}`;
  $('heading').title = searching ? `${prefix}${matches}${search ? ` for “${search}”` : ''} in ${current.path}` : current.path;
  const list = $('items');
  list.className = sort;
  const fragment = document.createDocumentFragment();
  rows = new Map();
  activeRow = null;
  const maxBytes = view.chart[0]?.bytes || Math.max(...items.map(entry => entry.bytes));
  for (const item of items) {
    const row = $('row').content.firstElementChild.cloneNode(true);
    row.dataset.index = rows.size;
    rows.set(item.id, row);
    row.style.setProperty('--accent', accent(item));
    const button = row.querySelector('.entry');
    button.title = `${item.path}\n${count(item.bytes, 'byte')}`;
    const share = percent(item.bytes, mapBytes());
    button.setAttribute('aria-label', `${item.dir ? 'Open folder' : 'Inspect file'} ${searching ? relative(item) : item.name}, ${size(item.bytes)}, ${share} of ${mapName()}`);
    if (!item.dir) setIcon(button, 'file');
    button.querySelector('.name').textContent = (editor ? relative(item) : item.name) + (item.dir ? '/' : '');
    if (editor) button.disabled = true;
    else if (searching) {
      const parent = relative(item).split('/').slice(0, -1);
      button.querySelector('.label').append(el('small', 'truncate', [current.name, ...parent].join(' / ')));
    }
    button.querySelector('.bar span').style.width = `${maxBytes ? 100 * item.bytes / maxBytes : 0}%`;
    button.querySelector('.bytes').textContent = size(item.bytes);
    button.querySelector('.stat').textContent = sort === 'files' ? (item.dir ? number.format(item.files) : '—') :
      sort === 'modified' ? date(item) : share;
    if (!editor) updateCollectButton(row.querySelector('.collect'), item);
    fragment.append(row);
  }
  list.replaceChildren(fragment);
  $('empty').hidden = !!items.length;
  if (!items.length && total) $('empty').replaceChildren();
  else if (!items.length) {
    const message = searching ? 'No matching files or folders' : view.scanning ? 'Scanning…' :
      current.errors ? 'Could not read all contents' : 'This folder is empty';
    $('empty').replaceChildren(icon(searching ? 'find' : 'folder'), el('span', '', message));
    if (searching && !editor) {
      const clear = el('button', '', search ? 'Clear search' : 'Clear filter');
      clear.onclick = clearSearch;
      $('empty').append(clear);
    }
  }
  $('pages').hidden = total <= limit || !items.length;
  $('previous').disabled = !offset;
  $('next').disabled = offset + items.length >= total;
  $('range').textContent = `${number.format(offset + 1)}–${number.format(offset + items.length)} of ${number.format(total)}`;
}

let rootBreakdown = [], renderedDepth, projectionChanged = false;
function renderDisk() {
  const root = view.ancestors[0] || view.current;
  const { capacity, available, scanned, elapsed_ms } = view;
  const scanning = view.scanning && !view.refreshing;
  const used = Math.max(0, capacity - available);
  $('used').textContent = capacity ? size(used) : '—';
  $('free').textContent = capacity ? size(available) : '—';
  $('capacity').textContent = capacity ? size(capacity) : '—';
  $('disk').title = capacity ? `${size(used)} used of ${size(capacity)} · View scan details` : 'View scan details';
  const bar = $('capacity-bar');
  bar.replaceChildren();
  if (!filtered() && view.current.id === 0) rootBreakdown = view.chart.map(item => item.bytes);
  let remaining = used;
  function portion(bytes, color) {
    const n = Math.min(remaining, bytes);
    if (n <= 0) return;
    const span = el('span');
    span.style.width = `${n * 100 / capacity}%`;
    span.style.backgroundColor = color;
    bar.append(span);
    remaining -= n;
  }
  rootBreakdown.forEach((bytes, i) => portion(bytes, palette[i % palette.length]));
  portion(remaining, '#88b9c3');
  $('indicator').classList.toggle('spinner', scanning);
  const duration = elapsed_ms < 1000 ? `${elapsed_ms} ms` : `${(elapsed_ms / 1000).toFixed(1)} s`;
  const started = longDate.format(view.started_at * 1000);
  $('progress').textContent = scanning ? `Scanning ${count(scanned, 'item')} · ${duration}` :
    `${view.refreshing ? 'Refreshing' : 'Indexed'} ${timestamp(view.started_at)}`;
  $('warnings').hidden = !root.errors;
  $('warnings').textContent = count(root.errors, 'read error');
  $('scan-root').textContent = root.path;
  properties($('scan-stats'), [
    ['Capacity', capacity ? size(capacity) : 'Unknown'], ['Used', capacity ? size(used) : 'Unknown'],
    ['Available', capacity ? size(available) : 'Unknown'], ['Scanned space', `${size(root.bytes)} · ${count(root.bytes, 'byte')}`],
    ['Items', `${count(root.files, 'file')} · ${count(root.dirs, 'folder')}`],
    ['Scan started', started], [scanning ? 'Scanning' : 'Scan complete', duration], ['Read errors', number.format(root.errors)],
  ]);
}

function syncControls() {
  $('search').value = query.search;
  const hasAge = query.older_than != null;
  $('filter').classList.toggle('applied', hasAge);
  $('filter').title = hasAge ? `${ageLabel()} · Edit filter (f)` : 'Filter by age (f)';
  if ((!editor || editor.applying) && history.state?.older_than !== query.older_than) {
    history.replaceState({ session, position, older_than: query.older_than }, '');
  }
  if (editor?.applying) {
    $('heading').textContent = `${ageLabel()} · Updating…`;
    $('heading').title = $('heading').textContent;
  } else if (!editor && (!renderedQuery || query.older_than !== renderedQuery.older_than)) {
    $('heading').textContent = hasAge ? ageLabel() : 'Contents';
    $('heading').title = $('heading').textContent;
  }
  const clear = hasAge && !query.search ? 'Clear filter' : 'Clear search';
  $('clear-search').classList.toggle('has-filter', hasAge);
  $('clear-search').setAttribute('aria-label', clear);
  $('clear-search').title = `${clear} (Esc)`;
  $('depth').value = query.depth;
  $('ring-label').textContent = count(query.depth, 'ring');
  $('sort').value = query.sort.replace('-', '');
  $('sort-label').textContent = $('sort').selectedOptions[0].textContent;
  const desc = query.sort.startsWith('-') === ($('sort').value === 'name');
  $('reverse').classList.toggle('desc', desc);
  $('reverse').title = `${desc ? 'Descending' : 'Ascending'} · Reverse order`;
  $('back').disabled = position === 0;
  $('forward').disabled = position === historyEntries.length - 1;
}

const historyEntries = [{ query }];
let position = 0;
const session = Date.now();
function readKey() {
  const key = new URLSearchParams(location.hash.slice(1)).get('key');
  const saved = editor && !editor.applying ? editor.query : query;
  history.replaceState({ session, position, older_than: saved.older_than }, '', location.pathname);
  if (key) sessionStorage.setItem('diskbloom-key', key);
  return sessionStorage.getItem('diskbloom-key');
}
const deleteKey = readKey();
window.addEventListener('hashchange', () => { if (readKey() !== deleteKey) restart(); });
window.addEventListener('pageshow', event => { if (event.persisted) restart(); });

function remember() {
  Object.assign(historyEntries[position], { query, selection: selected?.path, top: $('items').scrollTop });
}

function go(folder, selection, reveal) {
  if (editor || (folder.id === query.id && !query.search && !reveal)) return;
  remember();
  query = { ...query, id: folder.id, offset: 0, search: '' };
  historyEntries.splice(++position, Infinity, { query, path: folder.path, epoch: view.epoch });
  history.pushState({ session, position, older_than: query.older_than }, '');
  load({ selection, navigate: true, reveal });
}

function goUp() {
  const parent = view?.ancestors.at(-1);
  if (parent) go(parent, view.current.path);
}

window.addEventListener('popstate', event => {
  cancelDelete();
  if (event.state?.session !== session) return;
  if (editor) closeTimeline();
  else remember();
  position = event.state.position;
  const saved = historyEntries[position];
  query = { ...saved.query, depth: query.depth };
  load({ selection: saved.selection, top: saved.top, navigate: true });
});

let previewRevision = 0;
function stopLoading(replacingPreview = false) {
  clearTimeout(pollTimer);
  clearTimeout(searchTimer);
  pendingView?.controller.abort();
  if (pendingView?.preview && !replacingPreview) {
    api('cancel-timeline', {}, { preview: pendingView.preview }).catch(error => console.warn('Could not cancel preview:', error));
  }
  pendingView = null;
}

function connectionError(message, retry) {
  $('problem').textContent = message;
  $('connection').hidden = false;
  $('retry').onclick = retry;
}

async function fillSkippedPages(request, data, signal, preview) {
  const selection = range;
  const anchor = selection.anchor - selection.anchor % limit;
  const start = Math.min(anchor, request.offset) + limit;
  const end = Math.max(anchor, request.offset);
  if (end - start >= maxSelection) return;
  for (let offset = start; offset < end; offset += limit) {
    if (selection.pages.has(offset)) continue;
    const page = await api('view', { ...request, offset, depth: 1 }, { signal, epoch: data.epoch, preview });
    if (signal.aborted || range !== selection) return;
    if (page.scanning !== data.scanning || page.scanned !== data.scanned || page.total !== data.total || page.items.length !== limit) return cancelRange();
    selection.pages.set(offset, page.items);
  }
}

async function load(options = {}) {
  const preview = editor || query.older_than || options.background ? ++previewRevision : null;
  stopLoading(!!preview);
  if (!options.poll && !options.rangePage && !range?.review) cancelRange();
  const controller = new AbortController();
  pendingView = { controller, options, preview };
  if (editor?.timer) {
    clearTimeout(editor.timer);
    editor.timer = null;
  }
  if (editor && options.resolve) {
    editor.snapshot = null;
    pendingAge();
  }
  syncControls();
  $('connection').hidden = true;
  $('items').setAttribute('aria-busy', 'true');
  const { signal } = controller;
  const destination = historyEntries[position];
  let request = query, data, saved, cleanup;
  try {
    let epoch = view?.epoch;
    if (destination.path && (options.resolve || destination.epoch !== epoch)) {
      const current = await api('resolve', { path: destination.path }, { signal, epoch: null });
      if (signal.aborted) return;
      request = { ...query, id: current.id };
      epoch = current.epoch;
    }
    if (!view) cleanup = await api('cleanup', {}, { signal });
    const params = options.reveal ? { ...request, focus: options.reveal } :
      request.older_than && !request.offset ? { ...request, timeline: true } : request;
    data = await api('view', params, { signal, epoch, preview });
    if (options.reveal) request = { ...request, offset: data.offset };
    if (signal.aborted || restarting) return;
    if (options.rangePage && range && !range.review && view.epoch === data.epoch) {
      await fillSkippedPages(request, data, signal, preview);
    }
    if (!view || view.epoch !== data.epoch) {
      collectionRead?.abort();
      saved = cleanup?.state === 'running' || cleanupBusy() ? [] : await api('saved', {}, { signal, epoch: data.epoch });
    }
  } catch (error) {
    if (signal.aborted || restarting) return;
    if (error.status === 409 && !options.resolve) return load({ ...options, resolve: true });
    if (data && cleanup?.state === 'finished') showReceipt(cleanup, data.epoch);
    pendingView = null;
    $('loading').hidden = true;
    $('items').removeAttribute('aria-busy');
    if (editor) {
      $('heading').textContent = 'Could not update filter';
      $('heading').setAttribute('aria-busy', 'false');
    }
    connectionError(data ? `Cannot load the collector: ${error.message}` :
      'Cannot reach the scan. Make sure Diskbloom is still running.', () => load(options));
    return;
  }
  if (signal.aborted || restarting) return;
  const redirected = request.id !== data.current.id || (destination.path && destination.path !== data.current.path);
  if (redirected) request = { ...request, id: data.current.id };
  if (options.reveal && !redirected && filtered(data) && !data.items.some(item => item.path === options.selection)) {
    query = { ...request, offset: 0 };
    delete query.older_than;
    return load(options);
  }
  if (request.offset && (redirected || request.offset >= data.total)) {
    cancelRange();
    query = { ...query, offset: redirected ? 0 : Math.max(0, Math.ceil(data.total / limit) - 1) * limit };
    return load({ ...options, keep: false, last: !redirected && (!compact.matches || options.keyboard), top: 0 });
  }
  present(request, data, options, saved, cleanup);
}

function present(request, data, options, saved, cleanup) {
  if (editor?.applying) closeTimeline();
  document.body.classList.remove('pending-age');
  $('heading').setAttribute('aria-busy', 'false');
  $('loading').hidden = true;
  $('review').inert = $('delete').inert = !!editor;
  const previous = view;
  const sameEpoch = previous?.epoch === data.epoch;
  const sameFolder = previous?.current.path === data.current.path;
  const projected = projectionChanged;
  const filterChanged = sameFolder && (renderedQuery.older_than !== request.older_than ||
    (filtered(data) && renderedQuery.search !== request.search));
  const keep = options.keep && sameFolder;
  if (range && (!sameEpoch || !sameFolder)) cancelRange();
  if (range && !range.review) {
    const page = range.pages.get(request.offset);
    if ((!page || range.pages.size > 1) && (previous.scanning !== data.scanning || previous.scanned !== data.scanned || previous.total !== data.total) ||
        page?.some((entry, i) => entry.id !== data.items[i]?.id)) cancelRange();
    else if (request.offset < range.anchor + maxSelection && request.offset + limit - 1 > range.anchor - maxSelection) {
      range.pages.set(request.offset, data.items);
    }
  }
  pendingView = null;
  const oldFocus = $('items').contains(document.activeElement);
  const top = keep ? $('items').scrollTop : options.top || 0;
  const path = keep ? selected?.path : options.selection;
  const index = keep && activeRow ? Number(activeRow.dataset.index) : options.index ?? 0;
  if (previous && !sameEpoch) {
    cancelDelete();
    clearPulse();
    retrySave = null;
  }
  if (!sameEpoch || projected) rootBreakdown = [];
  renderedQuery = query = request;
  if (editor && editor.query.id !== query.id) editor.query = { ...editor.query, id: query.id };
  Object.assign(historyEntries[position], { query: editor?.query ?? query, path: data.current.path, epoch: data.epoch });
  view = data;
  $('filter').disabled = false;
  if (editor) {
    if (data.modified_before) editor.asOf = data.modified_before + query.older_than * 86400;
    drawTimeline();
  } else delete data.timeline;
  if (cleanup?.state === 'running') {
    const task = deletion = { executing: true };
    showCleanup('Cleanup in background');
    setTimeout(() => pollCleanup(task), 600);
  }
  if (!sameEpoch || !sameFolder || projected || filterChanged || previous.matched_bytes !== data.matched_bytes ||
      (previous.scanning && !previous.refreshing) || (previous.refreshing && !data.refreshing) || renderedDepth !== query.depth) {
    const navigate = options.navigate || filterChanged || renderedDepth !== query.depth;
    map.update(sameEpoch && !editor && !options.poll && (!projected || navigate), { newEpoch: !sameEpoch, navigate });
    renderedDepth = query.depth;
    projectionChanged = false;
  }
  if (!sameEpoch || !sameFolder || filterChanged) renderFolder();
  $('hub-name').textContent = editor ? 'Found' : filtered() ? 'Matches' : data.current.name;
  $('hub-size').textContent = size(mapBytes());
  $('manager-key').textContent = data.manager ? `Reveal in ${data.manager}` : '';
  renderList();
  renderDisk();
  function findEntry(path) {
    return data.current.path === path ? data.current : data.items.find(entry => entry.path === path) || map.byPath(path);
  }
  if ((!sameEpoch || projected || filterChanged) && $('details').open) {
    const entry = findEntry(inspected.path);
    if (entry) details(entry);
    else $('details').close();
  }
  const searching = query.search || filtered();
  const choice = (path && (!searching || path !== data.current.path) && findEntry(path)) ||
    (options.last ? data.items.at(-1) : data.items[Math.min(index, data.items.length - 1)]) || (searching ? null : data.current);
  selected = null;
  select(choice, !editor);
  $('items').inert = false;
  document.querySelector('.map').inert = $('inspector').inert = !!editor;
  $('items').scrollTop = options.last && !compact.matches ? $('items').scrollHeight : top;
  $('items').removeAttribute('aria-busy');
  if (options.navigate && compact.matches) window.scrollTo({ top: 0, behavior: 'instant' });
  if (options.keyboard || options.reveal || (oldFocus && !compact.matches)) focusRow();
  if (compact.matches && (options.page || (options.keyboard && !activeRow))) $('heading').scrollIntoView();
  if (compact.matches && options.scroll != null) window.scrollTo({ top: options.scroll, behavior: 'instant' });
  if (saved) {
    restoreNeeded = false;
    applyCollection(saved);
  } else if (previous !== data && previous?.scanning && !previous.refreshing) refreshCollection(!data.scanning);
  if (cleanup?.state === 'finished') showReceipt(cleanup);
  if (data.scanning || data.refreshing) pollTimer = setTimeout(() => load({ keep: true, poll: true }), 850);
  if (editor) previewDays();
}

const presets = [7, 30, 90, 180, 365, 730];
const daysInput = $('days');
const scrub = $('scrub');

function drawTimeline() {
  if (!editor || !view.timeline?.length) return;
  const bars = $('age-bars');
  const columns = Math.max(2, Math.round(bars.clientWidth / 9));
  const bins = view.timeline;
  if (editor.columns === columns && editor.bins.every((bytes, i) => bytes === bins[i])) return;
  editor.columns = columns;
  editor.bins = bins;
  const sizes = new Array(columns).fill(0);
  for (let i = 0; i < 365; i++) sizes[Math.floor(i * (columns - 1) / 365)] += bins[i];
  sizes[columns - 1] = bins[365];
  const peak = Math.max(...sizes);
  let profile = 'polygon(0 100%';
  for (let i = 0; i < columns; i++) {
    const y = sizes[i] ? (100 - Math.max(6, 100 * Math.sqrt(sizes[i] / peak))).toFixed(2) : 100;
    profile += `,${i * 100 / columns}% ${y}%,${(i + 1) * 100 / columns}% ${y}%`;
  }
  bars.style.clipPath = `${profile},100% 100%)`;
  $('age-track').style.setProperty('--tail', `${100 / columns}%`);
}
new ResizeObserver(drawTimeline).observe($('age-track'));

function showCutoff() {
  const valid = validDays(daysInput.value);
  const days = Number(daysInput.value);
  daysInput.style.width = `${Math.max(1, Math.min(10, daysInput.value.length))}ch`;
  daysInput.setAttribute('aria-invalid', !valid);
  $('day-unit').textContent = days === 1 ? 'day' : 'days';
  $('apply-age').disabled = !valid;
  if (!valid) {
    $('before').textContent = days > 0xffffffff ? 'Too many days' : 'Enter whole days above zero';
    $('before').title = 'Enter a positive whole number of days';
    return;
  }
  const cutoff = Math.max(0, editor.asOf - days * 86400);
  const date = `Before ${timestamp(cutoff).slice(0, 10)}`;
  $('before').textContent = date;
  $('before').title = longDate.format(cutoff * 1000);
  scrub.value = Math.min(days, 365);
  scrub.setAttribute('aria-valuetext', `${count(days, 'day')} · ${date}`);
  const tail = view.timeline?.[365];
  const matched = tail && query === renderedQuery && days === query.older_than ? view.matched_bytes / tail : 0;
  $('age-track').style.setProperty('--fraction', scrub.value / 365);
  $('age-track').style.setProperty('--beyond', days > 365 ? Math.max(0, 1 - matched) : 0);
  $('age-preset').value = days;
  for (const button of $('age-presets').children) button.setAttribute('aria-pressed', Number(button.value) === days);
  for (const tick of $('age-scale').children) {
    tick.classList.toggle('at', tick === $('age-scale').lastElementChild ? days >= 365 : parseInt(tick.textContent, 10) === days);
  }
}

function pendingAge() {
  document.body.classList.add('pending-age');
  if ($('loading').hidden) {
    $('loading').lastChild.textContent = 'Updating…';
    $('loading').hidden = false;
  }
  $('review').inert = $('delete').inert = $('items').inert = true;
  $('heading').textContent = $('heading').title = 'Updating…';
  $('heading').setAttribute('aria-busy', 'true');
}

function previewDays(value, initial = false) {
  if (value !== undefined) {
    daysInput.value = value;
    if (document.activeElement === daysInput) daysInput.select();
  }
  showCutoff();
  const days = Number(daysInput.value);
  if (initial) {
    query = { ...query, older_than: days, offset: 0 };
    pendingAge();
    return load();
  }
  const changed = !$('apply-age').disabled && query.older_than !== days;
  $('heading').setAttribute('aria-busy', changed || !!pendingView);
  if (!changed || pendingView || editor.timer) return;
  editor.timer = setTimeout(() => {
    editor.timer = null;
    if (!validDays(daysInput.value) || query.older_than === Number(daysInput.value)) return;
    query = { ...query, older_than: Number(daysInput.value), offset: 0 };
    load();
  }, 32);
}

function showTimeline(open) {
  document.body.classList.toggle('editing', open);
  $('timeline').hidden = $('age-commands').hidden = !open;
  $('filter').setAttribute('aria-expanded', open);
  $('heading').setAttribute('aria-live', open ? 'polite' : 'off');
  $('heading').setAttribute('aria-busy', open);
  for (const control of document.querySelectorAll('.sorting, .search-box, #pages, #empty, #help, #status, #disk, #review, #delete, #cleanup')) {
    control.inert = !!editor;
  }
  document.querySelector('.map').inert = $('inspector').inert = $('items').inert = true;
}

function openTimeline(keyboard = false) {
  if (!view || deletion || range || !$('cleanup-info').hidden || document.querySelector('dialog[open]')) return;
  if (editor?.applying) {
    editor.applying = false;
    showTimeline(true);
    $('heading').textContent = $('heading').title = 'Updating…';
  } else {
    if (editor) return;
    remember();
    const current = query === renderedQuery;
    editor = {
      query, asOf: Math.floor(Date.now() / 1000),
      snapshot: current && !projectionChanged && !pendingView?.options.resolve ? view : null,
      restore: current ? {
        selection: selected?.path, top: $('items').scrollTop, scroll: window.scrollY,
        keyboard: $('items').contains(document.activeElement),
      } : pendingView?.options ?? {},
    };
    if (pulseTimer) {
      clearPulse();
      map.clearPick();
    }
    showTimeline(true);
    $('age-bars').style.removeProperty('clip-path');
    previewDays(query.older_than ?? 90, true);
  }
  if (compact.matches) window.scrollTo({ top: 0, behavior: 'instant' });
  (keyboard ? daysInput : scrub).focus({ preventScroll: true });
}

function closeTimeline() {
  clearTimeout(editor.timer);
  editor = null;
  showTimeline(false);
}

function finishTimeline(action) {
  if (!editor || (action === 'apply' && $('apply-age').disabled)) return;
  const days = Number(daysInput.value);
  const changed = query.older_than !== days;
  if (action === 'apply' && (changed || pendingView || query !== renderedQuery)) {
    if (changed) query = { ...query, older_than: days, offset: 0 };
    editor.applying = true;
    showTimeline(false);
    pendingAge();
    historyEntries[position].query = query;
    if (changed || !pendingView) return load();
    syncControls();
    return;
  }
  const { query: original, snapshot, restore } = editor;
  closeTimeline();
  let options = {}, cached;
  if (action === 'cancel') {
    query = original;
    options = restore;
    if (snapshot?.epoch === view.epoch && !projectionChanged) cached = snapshot;
  } else if (action === 'clear') {
    query = { ...query, offset: 0 };
    delete query.older_than;
    if (!original.older_than && !original.offset && snapshot?.epoch === view.epoch) cached = snapshot;
  } else cached = view;
  if (!cached) {
    pendingAge();
    return load({ ...options, background: true });
  }
  stopLoading();
  syncControls();
  $('connection').hidden = true;
  present(query, cached, options);
}

function timelineKey(event) {
  const { key, target } = event;
  if (event.ctrlKey) return;
  if (editor.applying) {
    if (key === 'Escape') finishTimeline('cancel');
    else if (key === 'f' && !event.repeat) openTimeline(true);
    else return;
    event.preventDefault();
    return;
  }
  const current = validDays(daysInput.value) ? Number(daysInput.value) : query.older_than;
  if (key === 'Enter' && target.matches('button')) {
    if (event.repeat) event.preventDefault();
    return;
  }
  if (key === 'Enter' || key === 'f' || key === 'Escape' || key === 'x') {
    if (!event.repeat) finishTimeline(key === 'Escape' ? 'cancel' : key === 'x' ? 'clear' : 'apply');
  } else if (key === 'ArrowUp' || key === 'k') previewDays(presets.findLast(n => n < current) ?? current);
  else if (key === 'ArrowDown' || key === 'j') previewDays(presets.find(n => n > current) ?? current);
  else if (key === 'ArrowLeft' || key === 'h') previewDays(Math.max(1, current - 1));
  else if (key === 'ArrowRight' || key === 'l') previewDays(Math.min(0xffffffff, current + 1));
  else if (key === 'Backspace' || /^\d$/.test(key)) {
    if (target === daysInput) return;
    daysInput.focus({ preventScroll: true });
    daysInput.value = key === 'Backspace' ? daysInput.value.slice(0, -1) : key;
    daysInput.selectionStart = daysInput.selectionEnd = daysInput.value.length;
    previewDays();
  } else if (target !== daysInput || key.length !== 1) return;
  event.preventDefault();
}

for (const days of presets) {
  const button = el('button', '', days >= 365 ? `${days / 365}yr` : `${days}d`);
  button.value = days;
  button.setAttribute('aria-label', `${days} days`);
  button.onclick = () => {
    previewDays(days);
    scrub.focus({ preventScroll: true });
  };
  $('age-presets').append(button);
  $('age-preset').append(new Option(`${days} days`, days));
}
$('age-preset').onchange = event => previewDays(event.target.value);
daysInput.onfocus = () => daysInput.select();
daysInput.oninput = () => previewDays();
scrub.oninput = () => previewDays(scrub.value);
$('filter').onclick = () => openTimeline();
$('apply-age').onclick = () => finishTimeline('apply');
$('clear-age').onclick = () => finishTimeline('clear');
$('cancel-age').onclick = () => finishTimeline('cancel');

function search(text, clearFilter = false) {
  cancelRange();
  stopLoading();
  query = { ...query, offset: 0, search: text };
  if (clearFilter) delete query.older_than;
  searchTimer = setTimeout(load, text ? 135 : 0);
}

function clearSearch() {
  $('search').value = '';
  search('', !query.search);
}

function depth(value) {
  if (value < 1 || value > 6 || value === query.depth) return;
  query = { ...query, depth: value };
  load({ keep: true });
}

function sortBy(sort) {
  query = { ...query, sort, offset: 0 };
  load();
}

function page(delta, keyboard = false) {
  if (query !== renderedQuery) return;
  const offset = query.offset + delta * limit;
  if (offset >= 0 && offset < view.total) {
    query = { ...query, offset };
    load({ page: !keyboard, last: (keyboard || range) && delta < 0, keyboard, rangePage: !!range });
  }
}

function paintRange(cursor) {
  const { anchor, review } = range;
  range.first = Math.min(anchor, cursor);
  range.last = Math.max(anchor, cursor);
  const list = $(review ? 'collected' : 'items');
  let i = review ? 0 : renderedQuery.offset;
  for (const row of list.children) {
    row.classList.toggle('ranged', i >= range.first && i <= range.last);
    i++;
  }
  const status = $(review ? 'summary' : 'range-status');
  status.textContent = `${number.format(range.last - range.first + 1)} selected · Backspace ${review ? 'Remove' : 'Collect'} · Esc Cancel`;
  status.hidden = false;
}

function cancelRange() {
  if (!range) return;
  const { review } = range;
  range = null;
  for (const row of $(review ? 'collected' : 'items').querySelectorAll('.ranged')) row.classList.remove('ranged');
  if (review) summarizeCollection();
  else $('range-status').hidden = true;
}

function* rangeEntries({ first, last, pages }) {
  for (let i = first; i <= last; i++) yield pages.get(i - i % limit)[i % limit];
}

function applyRange() {
  if (!range || (!range.review && query !== renderedQuery)) return;
  const selection = range;
  const { review, first, last } = selection;
  cancelRange();
  if (last - first >= maxSelection) return announce(`Select at most ${maxSelection} rows`);
  if (review) {
    $('collected').children[first].querySelector('.open').focus({ preventScroll: true });
    saveCollection(collected.filter((_, i) => i < first || i > last));
  } else collect(rangeEntries(selection));
}

function rangeKey(event, row, review = false) {
  if (range && range.review !== review) cancelRange();
  const key = event.key;
  const extend = event.shiftKey && (key === 'ArrowUp' || key === 'ArrowDown');
  if (range) {
    if (key === 'Escape' || key === 'v') {
      if (!event.repeat) cancelRange();
    } else if (key === 'Backspace') {
      if (!event.repeat) applyRange();
    } else if (key.toLowerCase() !== 'd' && key.toLowerCase() !== 'x') return false;
    return true;
  }
  if (key !== 'v' && !extend) return false;
  if (!row || deletion || (!review && query !== renderedQuery) || (key === 'v' && event.repeat)) return true;
  const index = Number(row.dataset.index);
  const anchor = review ? index : query.offset + index;
  if (pulseTimer) {
    clearPulse();
    map.clearPick();
  }
  if (!review) {
    select(view.items[index]);
    focusRow();
  }
  range = { review, anchor, pages: review ? null : new Map([[query.offset, view.items]]) };
  paintRange(anchor);
  return !extend;
}

$('range-status').onclick = applyRange;

function activate(entry, shift) {
  if (editor || query !== renderedQuery || !entry) return;
  cancelRange();
  select(entry);
  if (shift) toggle(entry);
  else if (entry.dir && entry.id !== view.current.id) go(entry);
  else details(entry);
}

function focusRow() {
  if (!activeRow) return;
  activeRow.querySelector('.entry').focus({ preventScroll: true });
  activeRow.scrollIntoView({ block: 'nearest', inline: 'nearest' });
}

function move(index, review) {
  const total = review ? collected.length : view.total;
  if (!total || (!review && query !== renderedQuery)) return;
  index = Math.max(0, Math.min(index, total - 1));
  if (review) {
    $('collected').children[index].querySelector('.open').focus();
    return;
  }
  const offset = index - index % limit;
  if (offset !== query.offset) {
    query = { ...query, offset };
    load({ keyboard: true, rangePage: !!range, index: index - offset });
  } else {
    select(view.items[index - offset]);
    focusRow();
  }
}

let firstG;
window.addEventListener('blur', () => { firstG = undefined; });
window.addEventListener('pointerdown', () => { firstG = undefined; });
function moveKey(event, row, review, gg) {
  const key = event.key;
  const offset = review ? 0 : query.offset;
  const current = row ? offset + Number(row.dataset.index) : -1;
  if (key === 'g') {
    if (!event.repeat) {
      if (gg) move(0, review);
      else firstG = event.timeStamp;
    }
  } else if (key === 'G') move(Infinity, review);
  else if (key === 'Home') move(offset, review);
  else if (key === 'End') move(review ? Infinity : offset + view.items.length - 1, review);
  else if (key === 'ArrowDown' || key === 'j') move(current + 1, review);
  else if (key === 'ArrowUp' || key === 'k') move(current < 0 ? Infinity : current - 1, review);
  else if (!review && key === 'PageDown') page(1, true);
  else if (!review && key === 'PageUp') page(-1, true);
  else if (event.ctrlKey || key === 'PageUp' || key === 'PageDown') {
    const list = $(review ? 'collected' : 'items');
    const sample = row || list.firstElementChild;
    if (!sample) return true;
    const height = !review && compact.matches ? innerHeight - $('shelf').offsetHeight : list.clientHeight;
    const step = Math.max(1, Math.floor(height / sample.getBoundingClientRect().height / (event.ctrlKey ? 2 : 1)));
    const down = key.toLowerCase() === 'd' || key === 'PageDown';
    move(current < 0 ? (down ? 0 : Infinity) : current + (down ? step : -step), review);
  } else return false;
  return true;
}

function rowItem(event) {
  const row = event.target.closest('.row');
  return row && view.items[row.dataset.index];
}

$('items').addEventListener('focusin', event => {
  const entry = rowItem(event);
  if (entry && event.target.matches(':focus-visible')) select(entry);
});
$('items').onpointermove = event => {
  if (range || event.pointerType === 'touch') return;
  const entry = rowItem(event);
  if (entry) select(entry);
};
$('items').onclick = event => {
  const entry = rowItem(event);
  if (entry) activate(entry, event.shiftKey || !!event.target.closest('.collect'));
};
$('items').oncontextmenu = event => {
  const entry = rowItem(event);
  if (entry) {
    event.preventDefault();
    select(entry);
    details(entry);
  }
};
$('search').onfocus = cancelRange;
$('search').oninput = event => search(event.target.value);
$('clear-search').onclick = clearSearch;
$('depth').onchange = event => depth(Number(event.target.value));
$('sort').onchange = event => sortBy(event.target.value);
$('reverse').onclick = () => sortBy(query.sort.startsWith('-') ? query.sort.slice(1) : `-${query.sort}`);
$('previous').onclick = () => page(-1);
$('next').onclick = () => page(1);
$('up').onclick = goUp;
$('back').onclick = () => history.back();
$('forward').onclick = () => history.forward();
$('hub').onclick = () => view.ancestors.length ? goUp() : $('scan').showModal();
$('status').onclick = $('disk').onclick = () => { if (view) $('scan').showModal(); };
$('help').onclick = $('shortcuts').onclick = () => $('guide').showModal();
$('inspect').onclick = () => details(selected);
$('copy').onclick = () => copyPaths([selected]);
$('collect').onclick = () => toggle(selected);

function properties(list, pairs) {
  list.replaceChildren();
  for (const [key, value] of pairs) list.append(el('dt', '', key), el('dd', '', value));
}

let inspected;
function details(entry) {
  if (editor || $('items').inert) return;
  cancelRange();
  inspected = entry;
  const dialog = $('details');
  dialog.style.setProperty('--accent', accent(entry));
  setIcon(dialog, entry.dir ? 'folder' : 'file');
  $('title').textContent = entry.name;
  $('path').textContent = entry.path;
  const stats = [
    ['Kind', entry.dir ? 'Folder' : 'File'],
    ['Allocated', `${size(entry.bytes)} · ${count(entry.bytes, 'byte')}`],
    ['Modified', date(entry, longDate)],
  ];
  if (entry.dir) stats.push(['Files', number.format(entry.files)], ['Folders', number.format(entry.dirs)]);
  if (entry.errors) stats.push(['Read errors', number.format(entry.errors)]);
  properties($('properties'), stats);
  updateCollectButton($('collect-item'), entry);
  $('reveal-item').hidden = !view.manager;
  if (view.manager) $('reveal-item').replaceChildren(icon('open'), `Reveal in ${view.manager}`);
  $('open-item').hidden = entry.id === view.current.id;
  $('open-item').replaceChildren(entry.dir ? 'Open folder' : 'Show in folder', icon('open'));
  dialog.showModal();
}

async function showParent(entry) {
  const origin = document.activeElement;
  const epoch = view.epoch;
  let folder;
  try {
    const location = await api('view', { id: entry.id, limit: 1, depth: 1 });
    folder = location.ancestors.at(-1);
  } catch {
    return announce('Could not locate this item.');
  }
  if (editor || document.activeElement !== origin || epoch !== view.epoch) return;
  if (!folder) return announce('Already at the scan root');
  $('details').close();
  $('collection').close();
  if (folder.id === view.current.id && !query.search && rows.has(entry.id)) {
    select(entry);
    focusRow();
  } else go(folder, entry.path, entry.id);
}

async function reveal(entry) {
  if (!view.manager) return announce('No desktop file manager · Press y to copy the path');
  if (!deleteKey) return announce('Open the full URL printed by Diskbloom to reveal items.');
  try {
    await api('reveal', { id: entry.id }, { post: true });
  } catch (error) {
    announce(`Cannot reveal item: ${error.message}`);
  }
}

$('open-item').onclick = () => {
  if (!inspected.dir) return showParent(inspected);
  $('details').close();
  $('collection').close();
  go(inspected, inspected.path);
};
$('reveal-item').onclick = () => reveal(inspected);
$('copy-item').onclick = () => copyPaths([inspected]);
$('collect-item').onclick = () => toggle(inspected);

async function copyPaths(items) {
  if (!items.length) return announce('Collector is empty');
  const text = items.map(entry => entry.path).join('\n');
  try {
    await navigator.clipboard.writeText(text);
    announce(items.length === 1 ? 'Path copied' : `${count(items.length, 'path')} copied`);
  } catch {
    $('paths').value = text;
    $('manual').showModal();
    $('paths').select();
  }
}

function pathKey(event, entry) {
  const { key } = event;
  if (key !== 'y' && key !== 'Y' && key !== 'o' && key !== 'p') return false;
  if (!event.repeat) {
    if (key === 'Y') copyPaths(collected);
    else if (!entry) announce('Select an item first');
    else if (key === 'y') copyPaths([entry]);
    else if (key === 'o') reveal(entry);
    else showParent(entry);
  }
  return true;
}

const writer = crypto.randomUUID();
const writes = new Set(), collectedIds = new Set(), folders = new Set();
let collected = [], collectedBytes = 0, revision = 0, collectionRead, restoreNeeded = false, retrySave, pulseTimer;

function contains(entry, paths = folders) {
  if (!paths.size || !entry.id) return false;
  const path = entry.path;
  for (let i = path.indexOf('/'); i !== -1; i = path.indexOf('/', i + 1)) {
    if (paths.has(path.slice(0, i) || '/')) return true;
  }
  return false;
}

function hiddenParent(entry) {
  return entry.id === view.current.id && (filtered() || (renderedQuery.search && !view.items.length)) && !collectedIds.has(entry.id);
}

function updateCollectButton(button, entry) {
  if (button.id === 'collect-item') button.hidden = hiddenParent(entry);
  button.disabled = cleanupBusy();
  const direct = collectedIds.has(entry.id);
  const included = !direct && contains(entry);
  const action = button.disabled ? 'Collector available after cleanup' :
    direct ? 'Remove from collector' : included ? 'Included in a collected folder' : 'Add to collector';
  button.setAttribute('aria-label', `${action}: ${entry.name}`);
  button.setAttribute('aria-pressed', direct);
  button.classList.toggle('included', included);
  button.title = action;
  setIcon(button, direct || included ? 'check' : 'plus');
  const label = button.querySelector('span');
  if (label) label.textContent = direct ? 'Collected' : included ? 'Included' : 'Collect';
}

function toggle(entry) {
  if (editor || deletion || !entry || hiddenParent(entry)) return;
  cancelRange();
  if (collectedIds.has(entry.id)) saveCollection(collected.filter(item => item.id !== entry.id));
  else collect([entry]);
}

function collect(entries) {
  const additions = new Map(), parents = new Set();
  for (const entry of entries) {
    if (collectedIds.has(entry.id) || contains(entry)) continue;
    additions.set(entry.id, entry);
    if (entry.dir) parents.add(entry.path);
  }
  if (!additions.size) return announce('Already included in the collector');
  const next = collected.filter(entry => !contains(entry, parents));
  for (const entry of additions.values()) {
    if (contains(entry, parents)) continue;
    if (next.length >= maxSelection) return announce(`The collector holds up to ${maxSelection} items`);
    next.push(entry);
  }
  saveCollection(next);
}

function clearPulse() {
  clearTimeout(pulseTimer);
  for (const node of document.querySelectorAll('.row.pulse, #review.pulse')) node.classList.remove('pulse');
  $('collected-delta').hidden = true;
  if ($('collection').open && !range?.review) summarizeCollection();
  pulseTimer = null;
}

function pulse(added, entries, bytes, excluded) {
  const review = $('review');
  if (pulseTimer) {
    clearPulse();
    void review.offsetWidth;
  }
  map.tide(added ? 'pick' : 'undo', entries, { excluded });
  if (added) {
    for (const entry of entries) rows.get(entry.id)?.classList.add('pulse');
  }
  $('collected-delta').textContent = (added ? '+' : '−') + size(bytes);
  $('collected-delta').hidden = false;
  review.classList.add('pulse');
  if ($('collection').open) summarizeCollection();
  pulseTimer = setTimeout(clearPulse, 1100);
}

function ids() {
  return collected.map(entry => entry.id).join(',');
}

function saveCollection(next, clear = false) {
  if (editor || $('items').inert || restarting || deletion) return;
  if (!deleteKey) return report($('delete-hint').textContent);
  collectionRead?.abort();
  retrySave = null;
  const previous = collected, before = collectedBytes;
  const added = next.filter(entry => !collectedIds.has(entry.id));
  applyCollection(next);
  if (added.length) {
    const replaced = next.length < previous.length + added.length;
    pulse(true, added, Math.max(0, collectedBytes - before), replaced ? new Set(previous.map(entry => entry.id)) : null);
  } else if (next.length < previous.length) {
    pulse(false, previous.filter(entry => !collectedIds.has(entry.id)), before - collectedBytes);
  }
  const change = ++revision, epoch = view.epoch;
  const request = api('saved', { ids: ids() }, { post: true, revision: change, clear, epoch })
    .then(entries => {
      if (change === revision && epoch === view.epoch && !restarting) applyCollection(entries);
    })
    .catch(error => {
      if (change !== revision || restarting) return;
      if (error.status === 409) {
        if (epoch === view.epoch) rebind();
        announce('Map changed · check the collector');
        return;
      }
      if (epoch !== view.epoch) return;
      retrySave = () => saveCollection(collected, clear);
      cancelDelete();
      $('collected-size').textContent = 'Not saved';
      updateDeleteButtons();
      report(`Collector not saved: ${error.message}`, retrySave);
    })
    .finally(() => {
      writes.delete(request);
      if (!writes.size && restoreNeeded) refreshCollection(true);
    });
  writes.add(request);
}

function currentOptions() {
  return pendingView?.options || { keep: query === renderedQuery, poll: true };
}

function rebind() {
  cancelDelete();
  load({ ...currentOptions(), resolve: true });
}

async function refreshCollection(restore) {
  restoreNeeded ||= restore;
  if (writes.size || deletion || retrySave || restarting || (!restoreNeeded && !collected.length)) return;
  collectionRead?.abort();
  const controller = new AbortController();
  collectionRead = controller;
  try {
    const entries = restoreNeeded ? await api('saved', {}, { signal: controller.signal }) :
      await api('collect', { ids: ids() }, { signal: controller.signal });
    if (controller.signal.aborted || restarting) return;
    restoreNeeded = false;
    applyCollection(entries);
  } catch (error) {
    if (controller.signal.aborted || !restoreNeeded || restarting) return;
    if (error.status === 409) return rebind();
    connectionError(`Could not restore the collector: ${error.message}`, () => {
      $('connection').hidden = true;
      refreshCollection(true);
    });
  }
}

function applyCollection(entries) {
  if (range?.review && (entries.length !== collected.length || entries.some((entry, i) => entry.id !== collected[i].id))) cancelRange();
  collected = entries;
  collectedIds.clear();
  folders.clear();
  collectedBytes = 0;
  for (const entry of entries) {
    collectedIds.add(entry.id);
    if (entry.dir) folders.add(entry.path);
    collectedBytes += entry.bytes;
  }
  updateDeleteButtons();
  $('review').classList.toggle('has-items', !!collected.length);
  $('collected-count').hidden = !collected.length;
  $('collected-count').textContent = number.format(collected.length);
  $('collected-size').textContent = collected.length ? size(collectedBytes) : 'Empty';
  $('collected-size').title = `${count(collectedBytes, 'byte')} selected`;
  updateCollectButtons();
  if ($('collection').open) renderCollection();
}

function updateCollectButtons() {
  for (const entry of view.items) updateCollectButton(rows.get(entry.id).querySelector('.collect'), entry);
  if (selected) updateCollectButton($('collect'), selected);
  if ($('details').open) updateCollectButton($('collect-item'), inspected);
}

function summarizeCollection() {
  const delta = $('collected-delta');
  $('summary').textContent = `${count(collected.length, 'item')} · ${size(collectedBytes)} selected` +
    (delta.hidden ? '' : ` · ${delta.textContent}`);
  $('summary').title = count(collectedBytes, 'byte');
}

function renderCollection() {
  if (!range?.review) summarizeCollection();
  const list = $('collected');
  const focus = document.activeElement.closest('.chosen')?.dataset.index;
  list.replaceChildren();
  if (!collected.length) list.append(el('p', '', 'Close this list and press Backspace or tap + to collect an item.'));
  for (const entry of collected) {
    const row = el('div', 'chosen');
    row.dataset.index = list.childElementCount;
    const open = el('button', 'open');
    const label = el('span');
    label.append(el('span', 'truncate', entry.name), el('small', 'truncate', entry.path));
    open.append(icon(entry.dir ? 'folder' : 'file'), label, el('span', 'bytes', size(entry.bytes)));
    open.title = entry.path;
    open.onclick = () => details(entry);
    const remove = el('button', 'icon-button');
    remove.append(icon('close'));
    remove.title = `Remove ${entry.name} from collector`;
    remove.setAttribute('aria-label', remove.title);
    remove.disabled = cleanupBusy();
    remove.onclick = () => toggle(entry);
    row.append(open, remove);
    list.append(row);
  }
  if (focus !== undefined) {
    (list.children[Math.min(focus, collected.length - 1)]?.querySelector('.open') || $('collection').querySelector('.close')).focus();
  } else if (range?.review) {
    paintRange(range.anchor === range.first ? range.last : range.first);
  }
  $('copy-all').disabled = !collected.length;
  $('clear').disabled = !collected.length || !deleteKey || cleanupBusy();
}

$('collected').addEventListener('focusin', event => {
  const row = event.target.closest('.chosen');
  if (range?.review && row) paintRange(Number(row.dataset.index));
});
$('collection').oncancel = event => {
  if (range?.review) {
    event.preventDefault();
    cancelRange();
  }
};
$('collection').onclose = () => {
  if (range?.review) cancelRange();
};
$('review').onclick = () => {
  if (editor || $('items').inert) return;
  cancelRange();
  renderCollection();
  $('collection').showModal();
  $('collected').querySelector('.open')?.focus();
};
$('clear').onclick = () => {
  if (range) return;
  saveCollection([], true);
  announce('List cleared · files stay on disk');
};
$('copy-all').onclick = () => copyPaths(collected);

function report(message, retry) {
  $('report-message').textContent = message;
  $('report-actions').hidden = !retry;
  $('report-retry').onclick = retry ? () => {
    $('report').close();
    retry();
  } : null;
  if (!$('report').open) $('report').showModal();
}

let deletion;
function cleanupBusy() {
  return !!deletion?.executing;
}

function updateDeleteButtons() {
  const busy = cleanupBusy();
  $('review').hidden = $('review').disabled = busy;
  $('delete').hidden = busy || !collected.length;
  $('delete-hint').hidden = !!deleteKey;
  $('retry-save').hidden = !retrySave;
  $('retry-save').onclick = retrySave;
  for (const button of [$('delete'), $('delete-list')]) {
    button.disabled = busy || !collected.length || !deleteKey || !!retrySave;
    button.title = !deleteKey ? $('delete-hint').textContent :
      retrySave ? 'Save the collector before deleting' : 'Review for permanent deletion (D)';
  }
}

function closeReview() {
  document.body.classList.remove('cleaning');
  document.body.style.removeProperty('--remaining');
  $('delete-dialog').close();
  $('countdown').hidden = true;
  $('countdown').textContent = '';
}

function cancelDelete() {
  if (!deletion || deletion.executing) return;
  clearTimeout(deletion.timer);
  deletion.controller.abort();
  deletion = null;
  closeReview();
  map.tide('cancel', collected);
  if (restoreNeeded) refreshCollection(true);
}

async function beginDelete() {
  if (editor || $('items').inert || range || deletion || restarting || !collected.length) return;
  if (!deleteKey) return report($('delete-hint').textContent);
  if (retrySave) return report('Save the collector before deleting.', retrySave);
  if (pulseTimer) clearPulse();
  collectionRead?.abort();
  const task = { controller: new AbortController() };
  deletion = task;
  $('collection').close();
  document.body.classList.add('cleaning');
  document.body.style.setProperty('--remaining', 1);
  if (compact.matches) $('plot').scrollIntoView({ block: 'start', behavior: 'instant' });
  $('delete-title').textContent = 'Delete permanently?';
  $('start-delete').hidden = false;
  $('start-delete').disabled = true;
  $('delete-summary').textContent = 'Checking the collector…';
  $('delete-paths').replaceChildren();
  $('delete-dialog').showModal();
  map.tide('review', collected);
  await Promise.all(writes);
  if (deletion !== task) return;
  if (!collected.length) return cancelDelete();
  try {
    const plan = await api('prepare', { ids: ids() }, { post: true, signal: task.controller.signal });
    if (deletion !== task) return;
    task.review = plan.review;
    $('delete-summary').textContent = `${count(collected.length, 'item')} · ${size(plan.review.bytes)} selected`;
    $('delete-paths').replaceChildren(...collected.map(entry => {
      const row = el('li', 'path', entry.path);
      const change = plan.review.changes[entry.id];
      if (change) row.append(el('span', 'change', change));
      return row;
    }));
    $('delete-paths').parentElement.scrollTop = 0;
    map.tide('review', collected);
    task.ticket = plan.ticket;
    task.duration = plan.countdown_ms;
    $('start-delete').textContent = `Delete in ${task.duration / 1000}s`;
    $('start-delete').disabled = false;
    $('start-delete').focus({ preventScroll: true });
  } catch (error) {
    if (deletion !== task) return;
    cancelDelete();
    if (error.status === 409) rebind();
    report(`Cannot delete: ${error.message}`);
  }
}

async function countdown(task) {
  if (deletion !== task) return;
  const remaining = task.deadline - performance.now();
  if (remaining > 0) {
    const step = reducedMotion.matches ? 1000 : 100;
    const ticks = Math.ceil(remaining / step);
    const time = `${(ticks * step / 1000).toFixed(step === 1000 ? 0 : 1)}s`;
    map.clock(time);
    $('countdown').textContent = `Deleting in ${time}…`;
    document.body.style.setProperty('--remaining', remaining / task.duration);
    task.timer = setTimeout(() => countdown(task), remaining - (ticks - 1) * step);
    return;
  }
  if (document.hidden) return cancelDelete();
  task.executing = true;
  const entries = collected, epoch = view.epoch;
  const handoff = api('delete', { ticket: task.ticket }, { post: true, epoch });
  stopLoading();
  closeReview();
  map.tide('release', entries);
  showCleanup('Cleanup in background');
  const stays = entry => entry && !collectedIds.has(entry.id) && !contains(entry);
  const items = view.items.filter(stays);
  if (items.length !== view.items.length || !stays(selected)) {
    const index = Number(activeRow?.dataset.index || 0);
    const choice = stays(selected) ? selected : items[Math.min(index, items.length - 1)] ||
      (renderedQuery.search || filtered() ? null : view.current);
    view = { ...view, total: view.total - (view.items.length - items.length), items };
    renderList();
    selected = null;
    select(choice);
  }
  restoreNeeded = false;
  applyCollection([]);
  try {
    await handoff;
  } catch (error) {
    if (restarting || task !== deletion) return;
    if (error.status && error.status < 500 && error.status !== 423) {
      deletion = null;
      if (epoch === view.epoch && error.status !== 409) applyCollection(entries);
      else {
        updateDeleteButtons();
        updateCollectButtons();
        refreshCollection(true);
      }
      showCleanup('Deletion did not start', error.message);
      return reloadCleanup();
    }
    task.error = error.message;
  }
  if (restarting || task !== deletion) return;
  reloadCleanup();
  pollCleanup(task);
}

function reloadCleanup() {
  projectionChanged = true;
  load(currentOptions());
}

function expandCleanup(open) {
  $('cleanup-info').hidden = !open;
  $('cleanup-details').setAttribute('aria-expanded', open);
  if (open) $('cleanup-info').focus({ preventScroll: true });
}

function showCleanup(message, detail, success = false, retry) {
  expandCleanup(false);
  $('cleanup').hidden = false;
  $('cleanup-status').textContent = message;
  $('cleanup-status').classList.toggle('warning', detail !== undefined && !success);
  $('cleanup-details').hidden = detail === undefined;
  $('cleanup-dismiss').hidden = cleanupBusy();
  $('cleanup-info').textContent = detail ? `${message}\n${detail}` : message;
  $('cleanup-retry').hidden = !retry;
  $('cleanup-retry').onclick = retry || null;
}

$('cleanup-details').onclick = () => expandCleanup($('cleanup-info').hidden);
$('cleanup-dismiss').onclick = () => {
  expandCleanup(false);
  $('cleanup').hidden = true;
  $('review').focus({ preventScroll: true });
};

async function pollCleanup(task) {
  if (task !== deletion || restarting) return;
  if (document.hidden) {
    document.addEventListener('visibilitychange', () => pollCleanup(task), { once: true });
    return;
  }
  let result;
  try {
    result = await api('cleanup', {});
  } catch (error) {
    if (task !== deletion || restarting) return;
    if (error.status && error.status < 500) {
      return showCleanup('Cleanup status unavailable', error.message, false, () => {
        showCleanup('Checking cleanup');
        pollCleanup(task);
      });
    }
    if ($('cleanup-details').hidden) showCleanup('Cleanup status unavailable', error.message);
    setTimeout(() => pollCleanup(task), 1500);
    return;
  }
  if (task !== deletion || restarting) return;
  if (result.state === 'running') {
    if ($('cleanup-status').textContent !== 'Cleanup in background') showCleanup('Cleanup in background');
    setTimeout(() => pollCleanup(task), 600);
    return;
  }
  deletion = null;
  updateDeleteButtons();
  updateCollectButtons();
  if (result.state === 'finished') showReceipt(result);
  else showCleanup('No cleanup receipt', task.error || 'Check the collector and the files before trying again.');
  reloadCleanup();
  if (!result.success) refreshCollection(true);
}

async function showReceipt(result, epoch = view.epoch) {
  if (restarting) return;
  showCleanup(result.message, result.detail || '', result.success);
  if (!deleteKey) return;
  if (document.hidden) await new Promise(resolve => document.addEventListener('visibilitychange', resolve, { once: true }));
  try {
    await api('ack', { ticket: result.id }, { post: true, epoch });
  } catch (error) {
    console.warn('Could not acknowledge cleanup:', error.message);
  }
}

$('delete').onclick = $('delete-list').onclick = beginDelete;
$('delete-form').onsubmit = async event => {
  event.preventDefault();
  const task = deletion;
  if (!task?.ticket || $('start-delete').disabled || document.hidden) return;
  $('start-delete').disabled = true;
  $('cancel-delete').focus({ preventScroll: true });
  try {
    const confirmed = await api('confirm', { ticket: task.ticket }, { post: true, signal: task.controller.signal });
    if (task !== deletion) return;
    if (document.hidden) return cancelDelete();
    task.ticket = confirmed.ticket;
    $('delete-title').textContent = 'Permanent deletion';
    $('start-delete').hidden = true;
    $('countdown').hidden = false;
    task.deadline = performance.now() + task.duration;
    map.tide('drain', collected, { deadline: task.deadline });
    countdown(task);
  } catch (error) {
    if (task !== deletion) return;
    cancelDelete();
    if (error.status === 409) rebind();
    report(`Cannot start deletion: ${error.message}`);
  }
};
$('delete-dialog').oncancel = event => {
  event.preventDefault();
  cancelDelete();
};
window.addEventListener('pagehide', () => {
  cancelDelete();
  stopLoading();
});
document.addEventListener('visibilitychange', () => {
  if (document.hidden) cancelDelete();
});

for (const dialog of document.querySelectorAll('dialog')) {
  const close = dialog === $('delete-dialog') ? cancelDelete : () => dialog.close();
  dialog.querySelector('.close').onclick = close;
  dialog.addEventListener('click', event => {
    if (event.target !== dialog) return;
    const r = dialog.getBoundingClientRect();
    if (event.clientX < r.left || event.clientX > r.right || event.clientY < r.top || event.clientY > r.bottom) close();
  });
}

window.addEventListener('keydown', event => {
  const { key, target } = event;
  const gg = firstG !== undefined && event.timeStamp - firstG < 800;
  firstG = undefined;
  if (key === 'Enter' && (event.ctrlKey || event.metaKey || event.altKey || event.shiftKey || event.repeat) &&
      target.closest('#delete-dialog, #delete, #delete-list, #clear')) return event.preventDefault();
  if (event.isComposing || event.metaKey || event.altKey) return;
  const dialog = document.querySelector('dialog[open]');
  if (editor && !dialog) return timelineKey(event);
  if (!dialog && $('items').inert && target !== $('search') && key !== 'f' && key !== 'Escape') return;
  const review = target.closest('#collection');
  if (event.ctrlKey) {
    if (target === $('search') && key === 'u' && !event.shiftKey) {
      target.value = '';
      search('');
      return event.preventDefault();
    }
    if (!view || event.shiftKey || (dialog && !review) || target === $('cleanup-info') ||
        target.matches('input, textarea, select, [contenteditable]') || !['d', 'u'].includes(key.toLowerCase())) return;
    moveKey(event, review ? target.closest('.chosen') : activeRow, !!review, false);
    event.preventDefault();
    return;
  }
  if (key === ' ' && !target.closest('#cleanup') && !target.matches('input, textarea, select, [contenteditable]')) {
    event.preventDefault();
    return;
  }
  if (dialog) {
    if (target.matches('input, textarea, [contenteditable]')) return;
    if (review) {
      const row = target.closest('.chosen');
      if (rangeKey(event, row, true) || moveKey(event, row, true, gg) ||
          pathKey(event, row && collected[row.dataset.index])) return event.preventDefault();
      if (key.toLowerCase() === 'd' && !event.repeat) beginDelete();
      else if (key.toLowerCase() === 'x' && !event.repeat) $('clear').click();
      else if (key === 'Backspace') {
        if (row && !event.repeat && !event.shiftKey) row.querySelector('.icon-button').click();
      } else return;
    } else if (target.closest('#details') && pathKey(event, inspected)) return event.preventDefault();
    else if (key === 'Backspace') {
      if (target.closest('#details') && !event.shiftKey && !event.repeat && !collectedIds.has(inspected.id)) toggle(inspected);
    } else return;
    event.preventDefault();
    return;
  }
  if (!$('cleanup-info').hidden && key === 'Escape') {
    expandCleanup(false);
    $('cleanup-details').focus({ preventScroll: true });
    event.preventDefault();
    return;
  }
  if (target === $('cleanup-info')) return;
  if (target === $('search')) {
    if (key === 'Escape') {
      clearSearch();
      target.blur();
    } else if (key === 'Enter' || key === 'ArrowDown') {
      target.blur();
      load({ keyboard: true, highlight: true });
    } else return;
    event.preventDefault();
    return;
  }
  if (target.matches('input, textarea, select, [contenteditable]')) return;
  if (view && (rangeKey(event, activeRow) || moveKey(event, activeRow, false, gg) ||
      pathKey(event, query === renderedQuery && selected))) return event.preventDefault();
  if (target.closest('button') && key === 'Enter') return;
  if (key === '/') {
    $('search').focus();
    $('search').select();
  } else if (key === 'f') {
    if (!event.repeat) openTimeline(true);
  } else if (key === '?') $('guide').showModal();
  else if (key === 'Escape' && (query.search || query.older_than != null)) clearSearch();
  else if (!view) return;
  else if (key === 'ArrowLeft' || key === 'Escape') goUp();
  else if (key === 'ArrowRight' || key === 'Enter') activate(selected, event.shiftKey);
  else if (key === '+' || key === '=') depth(query.depth + 1);
  else if (key === '-') depth(query.depth - 1);
  else if (key === 'Backspace') {
    if (!event.shiftKey && !event.repeat && query === renderedQuery && selected && !collectedIds.has(selected.id)) toggle(selected);
  }
  else if (key.toLowerCase() === 'c' && !event.repeat) $('review').click();
  else if (key.toLowerCase() === 'd' && !event.repeat) beginDelete();
  else if (key.toLowerCase() === 'i' && selected) details(selected);
  else return;
  event.preventDefault();
});

$('toast').hidden = true;
load();

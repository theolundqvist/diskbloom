const QUIT = 1, EDIT = 2, TIMELINE = 4, REVIEW = 8, CHART = 16, COPY = 32, CELLS = 64;
const PANEL = 128, COLLECTOR = 256, AWAITING_PAINT = 512, COUNTDOWN = 1024;
const vertical = ['ArrowUp', 'ArrowDown'];
const arrows = ['ArrowLeft', 'ArrowRight', ...vertical];
const navigation = [...arrows, 'PageUp', 'PageDown', 'Home', 'End', 'Escape', 'Enter'];
const special = [...vertical, 'ArrowLeft', 'ArrowRight', 'Escape', 'Enter', 'Backspace', 'Tab',
  'Home', 'End', 'PageUp', 'PageDown', 'Delete', 'Insert', 'F1', 'BackTab'];

function keyCode(name) {
  const index = special.indexOf(name);
  return index < 0 ? name.codePointAt(0) : 0x110000 + index;
}

export const now = () => performance.timeOrigin + performance.now();

export async function loadTerminal({ pixels, cells, reduced, imports, attach }, days = 0) {
  const encoder = new TextEncoder();
  const decoder = new TextDecoder();
  const decode = (ptr, len) => decoder.decode(new Uint8Array(wasm.memory.buffer, ptr, len));
  const host = {
    ...imports,
    now, unix: () => Date.now() / 1000, reduced: () => +reduced,
    stamp(seconds, ptr) {
      const date = new Date(seconds * 1000);
      const two = n => String(n).padStart(2, '0');
      const day = `${date.getFullYear()}-${two(date.getMonth() + 1)}-${two(date.getDate())}`;
      const time = `${two(date.getHours())}:${two(date.getMinutes())}`;
      encoder.encodeInto(`${day} ${time}`, new Uint8Array(wasm.memory.buffer, ptr, 16));
    },
    pixels(x, y, w, h, ptr, iw, ih) {
      pixels(x, y, w, h, new Uint8ClampedArray(wasm.memory.buffer, ptr, iw * ih * 4), iw, ih);
    },
    sectors(x, y, w, h, ptr, count) {
      pixels(x, y, w, h, new Float32Array(wasm.memory.buffer, ptr, count * 6));
    },
    cells(ptr, length) { cells(new Uint32Array(wasm.memory.buffer, ptr, length / 4)); },
    error(ptr, length) { throw new Error(decode(ptr, length)); },
  };
  const { instance } = await WebAssembly.instantiateStreaming(fetch('browser.wasm', { credentials: 'omit' }), { host });
  const wasm = instance.exports;
  attach?.(wasm);
  wasm.init(1, days);

  function traverse(position) {
    if (wasm.flags() & (EDIT | TIMELINE | PANEL | REVIEW)) {
      wasm.key(keyCode('Escape'), 0, 0);
      return;
    }
    const delta = position - wasm.back_len();
    const code = keyCode(delta < 0 ? 'ArrowLeft' : 'ArrowRight');
    const available = delta < 0 ? wasm.back_len() : wasm.future_len();
    for (let n = Math.min(Math.abs(delta), available); n > 0; n--) wasm.key(code, 4, 0);
  }

  return command => {
    const { type, args } = command;
    reduced = command.reduced;
    if (command.presented) wasm.presented();
    let numeric = false;
    switch (type) {
      case 'resize': wasm.resize(...args); break;
      case 'blur': wasm.blur(); break;
      case 'history': traverse(args[0]); break;
      case 'key': wasm.key(...args); break;
      case 'mouse': numeric = wasm.mouse(...args); break;
      case 'paste': {
        const bytes = encoder.encode(args[0]);
        const ptr = wasm.paste_buffer(bytes.length);
        new Uint8Array(wasm.memory.buffer, ptr, bytes.length).set(bytes);
        wasm.paste();
        break;
      }
    }
    const delay = wasm.tick();
    const flags = wasm.flags();
    const copy = flags & COPY && (type === 'key' || type === 'mouse')
      ? decode(wasm.copy_ptr(), wasm.copy_len()) : '';
    return { flags, delay, numeric, copy, back: wasm.back_len(), future: wasm.future_len(), days: wasm.older_than() >>> 0 };
  };
}

const BG = 0x0d1019;
const quadrants = [4, 8, 1, 13, 9, 7, 11, 2, 6, 14];

function color(value) {
  return '#' + (value & 0xffffff).toString(16).padStart(6, '0');
}

function display(main, terminal, text) {
  const canvas = terminal.querySelector('canvas');
  const ctx = canvas.getContext('2d', { alpha: false });
  let cols, rows, cw, ch, ratio, fonts, baseline;
  let chart, plotted = false;
  let transcript = '', heading = '', selection = '';

  function clear() {
    ctx.fillStyle = '#0d1019';
    ctx.fillRect(0, 0, canvas.width, canvas.height);
  }

  function pixels(x, y, width, height, rgba, iw, ih) {
    clear();
    plotted = true;
    if (rgba instanceof Float32Array) {
      const cx = (x + width / 2) * cw, cy = (y + height / 2) * ch;
      for (let i = 0; i < rgba.length; i += 6) {
        const a = rgba[i] * cw, b = rgba[i + 1] * cw;
        const span = rgba[i + 3] - rgba[i + 2];
        const gap = Math.min(0.25 * cw / (a + b), span * 0.14);
        const start = rgba[i + 2] - Math.PI / 2 + gap, end = rgba[i + 3] - Math.PI / 2 - gap;
        ctx.beginPath();
        ctx.arc(cx, cy, b, start, end);
        ctx.arc(cx, cy, a, end, start, true);
        ctx.closePath();
        ctx.fillStyle = color(rgba[i + 4]);
        ctx.fill();
        if (rgba[i + 4] !== rgba[i + 5]) {
          ctx.strokeStyle = color(rgba[i + 5]);
          ctx.lineWidth = Math.min(0.16 * cw, b - a, a * span * 0.5);
          ctx.stroke();
        }
      }
      return;
    }
    const image = new ImageData(rgba, iw, ih);
    if (width * cw === iw && height * ch === ih) {
      ctx.putImageData(image, x * cw, y * ch);
      return;
    }
    chart ??= document.createElement('canvas');
    if (chart.width !== iw || chart.height !== ih) {
      chart.width = iw;
      chart.height = ih;
    }
    chart.getContext('2d').putImageData(image, 0, 0);
    ctx.drawImage(chart, x * cw, y * ch, width * cw, height * ch);
  }

  function shape(code, x, y) {
    if (code >= 0x2581 && code <= 0x2588) {
      const h = ch * (code - 0x2580) / 8;
      ctx.fillRect(x, y + ch - h, cw, h);
    } else if (code >= 0x2589 && code <= 0x258f) {
      ctx.fillRect(x, y, cw * (0x2590 - code) / 8, ch);
    } else if (code >= 0x2596 && code <= 0x259f) {
      const mask = quadrants[code - 0x2596];
      const half = Math.round(cw / 2);
      if (mask & 1) ctx.fillRect(x, y, half, ch / 2);
      if (mask & 2) ctx.fillRect(x + half, y, cw - half, ch / 2);
      if (mask & 4) ctx.fillRect(x, y + ch / 2, half, ch / 2);
      if (mask & 8) ctx.fillRect(x + half, y + ch / 2, cw - half, ch / 2);
    } else if (code === 0x2580 || code === 0x2594) {
      ctx.fillRect(x, y, cw, ch / (code === 0x2580 ? 2 : 8));
    } else if (code === 0x2590 || code === 0x2595) {
      const w = cw / (code === 0x2590 ? 2 : 8);
      ctx.fillRect(x + cw - w, y, w, ch);
    } else if (code === 0x25a0) {
      ctx.fillRect(x, y + Math.floor((ch - cw) / 2), cw, cw);
    } else {
      const weight = Math.max(1, Math.round(cw * (code === 0x2500 || code === 0x2502 ? 0.13 : 0.25)));
      if (code === 0x2502 || code === 0x2503 || code === 0x253b) {
        ctx.fillRect(x + Math.floor((cw - weight) / 2), y, weight, code === 0x253b ? ch / 2 : ch);
      }
      if (code === 0x2500 || code === 0x2501 || code === 0x253b || code === 0x2578) {
        ctx.fillRect(x, y + Math.floor((ch - weight) / 2), code === 0x2578 ? cw / 2 : cw, weight);
      } else if (code !== 0x2502 && code !== 0x2503) {
        return false;
      }
    }
    return true;
  }

  function cells(data) {
    if (!plotted) clear();
    plotted = false;
    heading = selection = '';
    let output = '', ink = -1, font = -1;
    let suffix = rows * cols * 3;
    for (let row = 0; row < rows; row++) {
      const start = row * cols * 3, y = row * ch;
      for (let col = 0; col < cols;) {
        const bg = data[start + col * 3 + 2];
        const left = col++;
        while (col < cols && data[start + col * 3 + 2] === bg) col++;
        if (bg !== BG) {
          ctx.fillStyle = color(bg);
          ctx.fillRect(left * cw, y, (col - left) * cw, ch);
          ink = -1;
        }
      }
      let line = '', selected = -1;
      for (let col = 0; col < cols; col++) {
        const i = start + col * 3;
        const code = data[i];
        if (!code) continue;
        const combined = suffix < data.length && data[suffix] === i / 3;
        if (code === 32 && !combined) {
          line += ' ';
          continue;
        }
        if ((code === 0x25a0 || code === 0x2713) && col + 2 < cols && data[i + 7] >>> 24) selected = line.length;
        const fg = data[i + 1], x = col * cw;
        if (fg !== ink) {
          ctx.fillStyle = color(fg);
          ink = fg;
        }
        if (!combined && code >= 0x2500 && code <= 0x25a0 && shape(code, x, y)) {
          line += code === 0x25a0 ? '■' : ' ';
          continue;
        }
        const bold = fg >>> 24;
        if (font !== bold) {
          ctx.font = fonts[bold];
          font = bold;
        }
        let glyph = String.fromCodePoint(code);
        while (suffix < data.length && data[suffix] === i / 3) {
          glyph += String.fromCodePoint(data[suffix + 1]);
          suffix += 2;
        }
        const width = col + 1 < cols && !data[i + 3] ? 2 * cw : cw;
        ctx.fillText(glyph, x + width / 2, y + baseline, width);
        line += glyph;
      }
      line = line.trimEnd();
      if (!heading && line) heading = line.trimStart();
      if (selected !== -1) selection = line.slice(selected);
      output += line + '\n';
    }
    if (transcript !== output) {
      transcript = output;
      text.textContent = output;
    }
  }

  function resize() {
    const scale = window.devicePixelRatio;
    const width = main.clientWidth, height = main.clientHeight;
    const cell = Math.max(1, Math.round(Math.min(10, Math.max(7, width / 49)) * scale));
    const columns = Math.max(1, Math.min(512, Math.floor(width * scale / cell)));
    const lines = height * scale / (2 * cell);
    const count = Math.max(1, Math.min(220, Math.floor(lines - (lines >= 32 ? 0.5 : 0))));
    const changed = cw !== cell || cols !== columns || rows !== count;
    if (!changed && scale === ratio) return;
    ratio = scale;
    cols = columns;
    rows = count;
    cw = cell;
    ch = 2 * cw;
    const size = Math.round(cw * 1.64);
    if (changed) {
      canvas.width = cols * cw;
      canvas.height = rows * ch;
      fonts = [`${size}px Terminal`, `bold ${size}px Terminal`];
      ctx.textAlign = 'center';
    }
    ctx.font = fonts[0];
    const metrics = ctx.measureText('Mg');
    baseline = Math.round((ch + metrics.actualBoundingBoxAscent - metrics.actualBoundingBoxDescent) / 2);
    Object.assign(terminal.style, {
      width: `${canvas.width / scale}px`, height: `${canvas.height / scale}px`,
      fontSize: `${size / scale}px`, lineHeight: `${ch / scale}px`,
      letterSpacing: `${(cw - ctx.measureText('M').width) / scale}px`,
    });
    return [cols, rows, ch / cw, cw];
  }

  function position(event) {
    const rect = terminal.getBoundingClientRect();
    return [Math.max(0, Math.min(cols - 1, Math.floor((event.clientX - rect.left) * cols / rect.width))),
      Math.max(0, Math.min(rows - 1, Math.floor((event.clientY - rect.top) * rows / rect.height)))];
  }

  return {
    pixels, cells, resize, position,
    get heading() { return heading; },
    get selection() { return selection; },
    get summary() { return transcript.trim().replace(/\s+/g, ' '); },
  };
}

const labels = {
  Escape: 'Esc', ArrowUp: '↑', ArrowDown: '↓', ArrowLeft: '←', ArrowRight: '→',
  Enter: '↵', Backspace: '⌫', Insert: '0–9', PageUp: 'PgUp', PageDown: 'PgDn', Keyboard: '/',
};

function touchKeys(shortcuts, flags) {
  let actions;
  if (flags & REVIEW) actions = ['Escape Cancel', ...vertical];
  else if (flags & TIMELINE) actions = ['Escape', ...arrows, 'Insert Days', 'x Clear', 'Enter Apply'];
  else if (flags & EDIT) actions = ['Escape', 'Keyboard Type', ...arrows, 'Backspace', 'Enter Keep'];
  else if (flags & COLLECTOR) actions = ['Escape', ...vertical, 'Backspace Remove', 'x Clear', 'd Delete'];
  else if (flags & PANEL) actions = ['Escape', ...vertical, 'PageUp', 'PageDown', 'Enter', 'q Quit'];
  else actions = ['Escape', 'V View', '/ Find', '? Help', flags & CELLS ? 't Pixels' : 't Blocks', ...vertical, 'Enter'];
  shortcuts.replaceChildren(...actions.map(action => {
    const [key, title] = action.split(' ');
    const button = document.createElement('button');
    button.dataset.key = key;
    const glyph = document.createElement('b');
    glyph.textContent = labels[key] ?? key;
    button.append(glyph);
    if (title) {
      const span = document.createElement('span');
      span.textContent = ' ' + title;
      button.append(span);
    }
    button.setAttribute('aria-label', title ? `${key} ${title}` : key);
    return button;
  }));
}

function consumes(flags, name, mods) {
  if (mods === 2 && name === 'c') return window.getSelection().isCollapsed;
  if (flags & TIMELINE) return !mods && (arrows.includes(name) || ['Escape', 'Enter', 'Backspace', 'Insert'].includes(name) || /^[0-9fhjklx]$/.test(name));
  if (flags & EDIT) {
    if (mods & 6) return mods === 2 && name === 'u';
    return navigation.includes(name) || ['Backspace', 'Delete', 'Tab'].includes(name) || /^.$/u.test(name);
  }
  if (mods & 6) {
    if ((flags & PANEL) && !(flags & COLLECTOR)) return false;
    return (mods === 2 && /^[dfub]$/.test(name)) || (mods === 4 && ['ArrowLeft', 'ArrowRight'].includes(name));
  }
  if (mods && (name === 'Backspace' || name === 'Enter')) return false;
  if (flags & REVIEW) return name === 'q' || (navigation.includes(name) && !['ArrowLeft', 'ArrowRight'].includes(name));
  if (navigation.includes(name) || name === 'Backspace') return true;
  if (flags & PANEL) return /^[qkjG?yYoplicCvdDxXgh]$/.test(name);
  return ['F1', 'Tab', 'BackTab'].includes(name) || (name.length === 1 && 'qkjgG?yYopliIecCvdDxX[]Rf/h~sr+=Vt-'.includes(name));
}

function bindHistory(submit) {
  const session = performance.timeOrigin;
  let latest, moving, requested, end = 0, age = 0;

  function sync() {
    if (!latest || moving != null || requested != null) return;
    const { back, future } = latest;
    const state = history.state;
    const next = { session, position: back, older_than: age };
    if (state?.session !== session) {
      history.replaceState(next, '');
      end = back;
    } else if (back > state.position && back + future !== end) {
      history.pushState(next, '');
      end = back;
    } else if (back !== state.position) {
      moving = back;
      history.go(back - state.position);
    } else if (age !== state.older_than) {
      history.replaceState(next, '');
    }
  }

  window.addEventListener('popstate', ({ state }) => {
    if (state?.session !== session) return;
    const target = moving;
    moving = null;
    if (target === state.position) sync();
    else {
      requested = state.position;
      submit('history', [requested]);
    }
  });
  return (reply, command) => {
    latest = reply;
    if (!(reply.flags & TIMELINE)) age = reply.days;
    if (command.type === 'history' && command.args[0] === requested) requested = null;
    sync();
  };
}

export async function mountTerminal(connect, writeClipboard) {
  const main = document.querySelector('main');
  const terminal = document.querySelector('#terminal');
  const text = document.querySelector('#text');
  const status = document.querySelector('#status');
  const entry = document.querySelector('#entry');
  const shortcuts = document.querySelector('nav');
  const dialog = document.querySelector('dialog');
  const paths = document.querySelector('#paths');
  const exit = document.querySelector('#exit');
  const reopen = exit.querySelector('button');
  const motion = matchMedia('(prefers-reduced-motion: reduce)');
  const screen = display(main, terminal, text);
  const syncHistory = window === window.top ? bindHistory(submit) : null;
  const queue = [];
  let client, inFlight, timer, animation, paint, paintedAt, shortcutMode;
  let flags = 0, revision = 0, wakePending = false, drew = false;
  let hover = -1, pointer, lastDown, finding = false;
  let lastHeading = '', lastSelection = '';

  function keyboard(numeric) {
    entry.hidden = false;
    entry.inputMode = numeric ? 'numeric' : 'text';
    entry.enterKeyHint = numeric ? 'done' : 'search';
    entry.setAttribute('aria-label', numeric ? 'Number of days' : 'Find names');
    entry.focus({ preventScroll: true });
  }

  function announce(message) {
    if (status.textContent !== message) status.textContent = message;
  }

  function feedback(previous) {
    status.classList.add('ready');
    if (flags & COUNTDOWN) announce('Cleanup countdown started. Press Escape to cancel.');
    else if (flags & REVIEW) {
      if (paintedAt == null) announce('Preparing cleanup review.');
      else if (previous & AWAITING_PAINT) announce(`Review cleanup. Enter starts the countdown. Escape cancels. ${screen.summary}`);
    } else if (flags & TIMELINE) announce('Filter by age. Type days, Enter to apply, Escape to cancel.');
    else if (flags & EDIT) announce('Find names. Enter to keep, Escape to clear.');
    else if (flags & PANEL && !(flags & COLLECTOR)) {
      if (!(previous & PANEL) || previous & (COLLECTOR | REVIEW)) announce(screen.summary);
      else if (screen.heading !== lastHeading) announce(screen.heading);
    } else if (flags & COLLECTOR && !screen.selection) announce('Collector empty.');
    else if (flags & COLLECTOR && !(previous & COLLECTOR)) announce(`Collector. ${screen.selection}`);
    else if (screen.heading !== lastHeading) announce(screen.heading);
    else if (screen.selection && (screen.selection !== lastSelection || flags !== previous)) announce(screen.selection);
    else if (!(flags & PANEL) && previous & (REVIEW | PANEL | TIMELINE | EDIT)) announce('Back to disk view.');
    lastHeading = screen.heading;
    lastSelection = screen.selection;
  }

  async function copy(value) {
    if (writeClipboard && await writeClipboard(value)) {
      announce('Copied to clipboard.');
      return;
    }
    if (flags & QUIT) return;
    if (flags & REVIEW) blur();
    paths.value = value;
    paths.rows = Math.min(6, value.split('\n').length);
    dialog.showModal();
    paths.focus();
    paths.select();
  }

  function cancelWake() {
    clearTimeout(timer);
    cancelAnimationFrame(animation);
  }

  function resetPaint() {
    cancelAnimationFrame(paint);
    paint = paintedAt = null;
  }

  function finish(error) {
    if (flags & QUIT && !exit.hidden) return;
    flags = QUIT;
    cancelWake();
    resetPaint();
    client?.close?.();
    dialog.close();
    status.hidden = terminal.hidden = entry.hidden = shortcuts.hidden = true;
    if (error) exit.querySelector('p').textContent = `DuBetter could not continue. ${error.message || error}`;
    exit.hidden = false;
    reopen.focus({ preventScroll: true });
  }

  function wake() {
    if (!revision || document.hidden || flags & QUIT) return;
    if (inFlight) wakePending = true;
    else submit('tick');
  }

  function schedulePaint() {
    if (paint != null || paintedAt != null || document.hidden) return;
    // The second callback follows a paint of this review at this grid size.
    paint = requestAnimationFrame(() => {
      paint = requestAnimationFrame(() => {
        paint = null;
        if (!document.hidden && flags & AWAITING_PAINT) {
          paintedAt = performance.now();
          wake();
        }
      });
    });
  }

  function reply(result, image, grid) {
    if (flags & QUIT) return;
    const previous = flags;
    flags = result.flags;
    if (flags & QUIT) return finish();
    if (grid && inFlight.revision === revision) {
      if (image) screen.pixels(...image);
      screen.cells(grid);
      drew = true;
    }
    if (!(flags & REVIEW) || flags & COUNTDOWN) resetPaint();
    else if (drew && flags & AWAITING_PAINT) schedulePaint();
    if (window !== window.top && (previous ^ flags) & (CHART | PANEL | TIMELINE | EDIT)) {
      const mapOnly = flags & CHART && !(flags & (PANEL | TIMELINE | EDIT));
      terminal.style.touchAction = mapOnly ? 'pan-y pinch-zoom' : '';
    }
    const mode = flags & (EDIT | TIMELINE | REVIEW | PANEL | CELLS | COLLECTOR);
    if (mode !== shortcutMode) {
      touchKeys(shortcuts, flags);
      shortcutMode = mode;
    }
    if (inFlight.find) finding = false;
    if (flags & EDIT && !(previous & EDIT)) keyboard(false);
    if (result.numeric && flags & TIMELINE) keyboard(true);
    if (!finding && !(flags & (EDIT | TIMELINE)) && !entry.hidden) {
      entry.hidden = true;
      entry.value = '';
      text.focus({ preventScroll: true });
    }
    if (drew || flags !== previous) feedback(previous);
    if (result.copy) copy(result.copy);
    syncHistory?.(result, inFlight);
    inFlight = null;
    pump();
    if (inFlight || document.hidden) return;
    if (wakePending) wake();
    else if (result.delay >= 0 && result.delay <= 16) animation = requestAnimationFrame(wake);
    else if (result.delay > 16) timer = setTimeout(wake, result.delay);
  }

  function pump() {
    while (!inFlight && queue.length) {
      const command = queue.shift();
      const { type, args } = command;
      const confirm = (type === 'key' && args[0] === keyCode('Enter')) || (type === 'mouse' && args[0] === 1);
      if (confirm && paintedAt != null && (command.at < paintedAt || command.double)) continue;
      cancelWake();
      inFlight = command;
      wakePending = drew = false;
      const presented = !!(flags & AWAITING_PAINT) && paintedAt != null && command.at >= paintedAt && !document.hidden;
      try {
        client.send({ type, args, at: command.at, presented, reduced: motion.matches });
      } catch (error) {
        finish(error);
      }
    }
  }

  function submit(type, args = [], at = performance.now(), double = false) {
    if (!client || flags & QUIT) return;
    const find = type === 'key' && args[0] === keyCode('/') && !(flags & (EDIT | TIMELINE | PANEL));
    if (find) {
      finding = true;
      keyboard(false);
    }
    const tail = queue.at(-1);
    if (tail?.type === type && (type === 'resize' || (type === 'mouse' && (args[0] === 0 || args[0] === 3) && tail.args[0] === args[0]))) queue.pop();
    queue.push({ type, args, at, double, revision, find });
    pump();
  }

  function resize() {
    if (flags & QUIT) return;
    const dimensions = screen.resize();
    if (!dimensions) return;
    resetPaint();
    revision++;
    hover = -1;
    pointer = null;
    submit('resize', dimensions);
  }

  function viewport() {
    if (window.visualViewport?.scale === 1) document.body.style.height = `${visualViewport.height}px`;
    resize();
  }

  function key(name, mods = 0, repeat = false, at) {
    hover = -1;
    submit('key', [keyCode(name), mods, +repeat], at);
  }

  function keydown(event) {
    if (dialog.open || event.defaultPrevented || event.metaKey || event.isComposing || event.keyCode === 229) return;
    if (flags & QUIT) {
      if (event.key === 'Enter' && !event.repeat && !event.ctrlKey && !event.altKey) {
        event.preventDefault();
        location.reload();
      }
      return;
    }
    if (event.target.closest('button') && ['Enter', ' ', 'Tab'].includes(event.key)) return;
    const name = event.key === 'Tab' && event.shiftKey ? 'BackTab' : event.key;
    const mods = +event.shiftKey | (+event.ctrlKey << 1) | (+event.altKey << 2);
    if (!consumes(finding ? EDIT : flags, name, mods)) return;
    event.preventDefault();
    key(name, mods, event.repeat, event.timeStamp);
  }

  function paste(value) {
    if (!value) return;
    hover = -1;
    submit('paste', [value]);
  }

  function typed(event) {
    if (event.isComposing) return;
    const value = entry.value;
    entry.value = '';
    if (/^.$/u.test(value)) key(value);
    else paste(value);
  }

  function mouse(kind, col, row, gesture) {
    if (dialog.open || flags & QUIT) return;
    const cell = row * 512 + col;
    if (kind === 0 && (hover === cell || !window.getSelection().isCollapsed)) return;
    hover = kind === 0 ? cell : -1;
    submit('mouse', [kind, col, row], gesture?.at, gesture?.double);
  }

  function down(event) {
    if (!event.isPrimary || event.shiftKey || event.metaKey || ![0, 2].includes(event.button)) return;
    event.preventDefault();
    if (entry.hidden) text.focus({ preventScroll: true });
    window.getSelection().removeAllRanges();
    const [col, row] = screen.position(event);
    if (event.button === 2 || event.ctrlKey) return mouse(2, col, row);
    terminal.setPointerCapture(event.pointerId);
    const pending = event.pointerType === 'touch' && !(flags & TIMELINE);
    const { timeStamp: at, clientX: x, clientY: y } = event;
    const double = lastDown && at - lastDown.at < 500 && Math.hypot(x - lastDown.x, y - lastDown.y) < 12;
    lastDown = { at, x, y };
    pointer = { id: event.pointerId, col, row, pending, scrolling: false, at, double };
    if (!pending) mouse(1, col, row, pointer);
  }

  function move(event) {
    if (!event.isPrimary) return;
    const [col, row] = screen.position(event);
    if (!pointer) {
      if (!event.buttons && event.pointerType !== 'touch') mouse(0, col, row);
      return;
    }
    if (pointer.id !== event.pointerId) return;
    if (pointer.pending) {
      if (Math.abs(row - pointer.row) < 2) return;
      pointer.scrolling = true;
      mouse(row < pointer.row ? 6 : 5, col, row);
    } else {
      if (pointer.col === col && pointer.row === row) return;
      mouse(3, col, row);
    }
    pointer.col = col;
    pointer.row = row;
  }

  function up(event) {
    if (pointer?.id !== event.pointerId) return;
    const gesture = pointer;
    pointer = null;
    const { col, row, pending, scrolling } = gesture;
    if (pending) {
      if (scrolling || event.type !== 'pointerup') return;
      mouse(1, col, row, gesture);
    }
    mouse(4, col, row);
  }

  function blur() {
    if (flags & QUIT) return;
    resetPaint();
    pointer = null;
    finding = false;
    const pendingResize = queue.findLast(command => command.type === 'resize');
    queue.length = 0;
    submit('blur');
    if (pendingResize) submit('resize', pendingResize.args);
  }

  function listen() {
    new ResizeObserver(resize).observe(main);
    window.addEventListener('resize', viewport);
    window.visualViewport?.addEventListener('resize', viewport);
    window.addEventListener('blur', blur);
    window.addEventListener('pagehide', blur);
    window.addEventListener('focus', wake);
    document.addEventListener('visibilitychange', () => document.hidden ? blur() : wake());
    motion.addEventListener('change', wake);
    document.addEventListener('keydown', keydown);
    document.addEventListener('paste', event => {
      if (dialog.open || !(finding || flags & (EDIT | TIMELINE))) return;
      event.preventDefault();
      paste(event.clipboardData.getData('text/plain'));
    });
    entry.addEventListener('beforeinput', event => {
      if (event.isComposing) return;
      const action = { deleteContentBackward: 'Backspace', deleteContentForward: 'Delete', insertLineBreak: 'Enter' }[event.inputType];
      if (action) {
        event.preventDefault();
        key(action, 0, false, event.timeStamp);
      }
    });
    entry.addEventListener('input', typed);
    entry.addEventListener('compositionend', typed);
    shortcuts.addEventListener('pointerdown', event => event.preventDefault());
    function shortcut(button, at) {
      const name = button.dataset.key;
      if (entry.hidden) text.focus({ preventScroll: true });
      if (name === 'Keyboard') return keyboard(false);
      if (name === 'Insert') keyboard(true);
      key(name, 0, false, at);
    }
    shortcuts.addEventListener('touchend', event => {
      event.preventDefault();
      const button = event.target.closest('button');
      if (button && !event.touches.length && event.changedTouches.length === 1) {
        const touch = event.changedTouches[0];
        if (button.contains(document.elementFromPoint(touch.clientX, touch.clientY))) shortcut(button, event.timeStamp);
      }
    }, { passive: false });
    shortcuts.addEventListener('click', event => {
      const button = event.target.closest('button');
      if (button) shortcut(button, event.timeStamp);
    });
    terminal.addEventListener('pointerdown', down);
    terminal.addEventListener('pointermove', move);
    terminal.addEventListener('pointerup', up);
    terminal.addEventListener('pointercancel', up);
    terminal.addEventListener('lostpointercapture', up);
    terminal.addEventListener('pointerleave', event => {
      if (!pointer && event.pointerType !== 'touch' && hover >= 0) mouse(0, 0, 0);
    });
    terminal.addEventListener('contextmenu', event => { if (!event.shiftKey) event.preventDefault(); });
    terminal.addEventListener('wheel', event => {
      if (event.ctrlKey || event.metaKey || !event.deltaY) return;
      if (window !== window.top && !document.hasFocus()) return;
      event.preventDefault();
      mouse(event.deltaY < 0 ? 5 : 6, ...screen.position(event));
    }, { passive: false });
  }

  reopen.addEventListener('click', () => location.reload());
  dialog.querySelector('button').addEventListener('click', () => dialog.close());
  dialog.addEventListener('close', () => { paths.value = ''; });
  announce('Loading DuBetter…');
  async function open() {
    client = await connect({
      reply, wake, error: finish, reduced: motion.matches,
      pixels: screen.pixels,
      cells(data) { screen.cells(data); drew = true; },
    });
    if (flags & QUIT) client.close?.();
  }
  try {
    await Promise.all([open(), document.fonts.load('16px Terminal'), document.fonts.load('bold 16px Terminal')]);
    if (flags & QUIT) return;
    viewport();
    listen();
    if (window === window.top) text.focus({ preventScroll: true });
  } catch (error) {
    finish(error);
  }
}

if (typeof document !== 'undefined' && document.querySelector('script[data-sample]')) {
  mountTerminal(async host => {
    const run = await loadTerminal(host);
    return { send: command => host.reply(run(command)) };
  });
}

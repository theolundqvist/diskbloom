import { loadTerminal, mountTerminal, now } from './app.js';

function options() {
  const age = new URLSearchParams(location.search).get('older_than') ?? history.state?.older_than;
  const days = /^\d+$/.test(age) && +age <= 0xffffffff ? +age : 0;
  let key = new URLSearchParams(location.hash.slice(1)).get('key');
  history.replaceState({ older_than: days }, '', location.pathname);
  try {
    if (key) sessionStorage.setItem('diskbloom-key', key);
    else key = sessionStorage.getItem('diskbloom-key');
  } catch (error) {
    if (error.name !== 'SecurityError' && error.name !== 'QuotaExceededError') throw error;
  }
  return { key, days };
}

function connect(host) {
  const { key, days } = options();
  const worker = new Worker(import.meta.url, { type: 'module', name: 'Diskbloom' });
  const close = () => worker.terminate();
  let recycle;
  function send(command) {
    const visible = command.type !== 'blur' && document.visibilityState === 'visible' && document.hasFocus();
    command.authorizedAt = visible ? Math.min(now(), performance.timeOrigin + command.at) : 0;
    if (recycle) {
      command.recycle = recycle;
      worker.postMessage(command, recycle);
      recycle = null;
    } else worker.postMessage(command);
  }

  return new Promise((resolve, reject) => {
    let ready = false;
    function failed(message) {
      close();
      if (ready) host.error(message);
      else reject(new Error(message));
    }
    worker.onerror = event => failed(event.message || 'The terminal worker could not load.');
    worker.onmessage = ({ data }) => {
      switch (data.type) {
        case 'ready': ready = true; resolve({ send, close }); break;
        case 'wake': host.wake(); break;
        case 'reload': close(); location.reload(); break;
        case 'error': failed(data.message); break;
        case 'reply': {
          const { result, image, grid } = data;
          if (grid) recycle = buffers(grid, image);
          try {
            host.reply(result, image, grid);
          } catch (error) {
            failed(error.message);
          }
          break;
        }
      }
    };
    worker.postMessage({ key, days, reduced: host.reduced });
  });
}

async function writeClipboard(value) {
  if (!navigator.clipboard?.writeText) return false;
  return navigator.clipboard.writeText(value).then(() => true, () => false);
}

function buffers(grid, image) {
  return image ? [grid.buffer, image[4].buffer] : [grid.buffer];
}

function copyFrame(data, buffer) {
  if (buffer?.byteLength !== data.byteLength) return data.slice();
  const copy = new data.constructor(buffer);
  copy.set(data);
  return copy;
}

async function startWorker({ key, days, reduced }) {
  const { createRpc } = await import('./rpc.js');
  const error = message => postMessage({ type: 'error', message: message.message || String(message) });
  const rpc = createRpc(key, {
    wake: () => postMessage({ type: 'wake' }),
    reload: () => postMessage({ type: 'reload' }),
    error,
  });
  let authorizedAt = 0;
  let grid, image, gridBuffer, imageBuffer;
  const run = await loadTerminal({
    reduced,
    attach: rpc.attach,
    imports: {
      ...rpc.imports,
      permit_start: deadline => +(authorizedAt > 0 && authorizedAt >= deadline),
    },
    pixels(x, y, w, h, rgba, iw, ih) {
      image = [x, y, w, h, copyFrame(rgba, imageBuffer), iw, ih];
    },
    cells(data) { grid = copyFrame(data, gridBuffer); },
  }, days);

  self.onmessage = ({ data }) => {
    try {
      if (data.recycle) {
        gridBuffer = data.recycle[0];
        if (data.recycle[1]) imageBuffer = data.recycle[1];
      }
      // Only a visible page can authorize a tick past the review deadline.
      authorizedAt = data.authorizedAt;
      const result = run(data);
      authorizedAt = 0;
      if (grid) {
        postMessage({ type: 'reply', result, grid, image }, buffers(grid, image));
        grid = image = null;
      } else postMessage({ type: 'reply', result });
    } catch (cause) {
      error(cause);
    }
  };
  postMessage({ type: 'ready' });
}

if (typeof document === 'undefined') {
  self.onmessage = ({ data }) => {
    startWorker(data).catch(error => postMessage({ type: 'error', message: error.message }));
  };
} else {
  window.addEventListener('hashchange', () => {
    if (location.hash) location.reload();
  });
  window.addEventListener('pageshow', event => { if (event.persisted) location.reload(); });
  mountTerminal(connect, writeClipboard);
}

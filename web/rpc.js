export function createRpc(key, options) {
  if (typeof DedicatedWorkerGlobalScope === 'undefined' || !(self instanceof DedicatedWorkerGlobalScope)) {
    throw new Error('The local explorer needs a dedicated worker');
  }
  const writer = crypto.randomUUID();
  const decoder = new TextDecoder();
  const encoder = new TextEncoder();
  let memory, reply, active, revision = 0;

  function text(ptr, length) {
    return decoder.decode(new Uint8Array(memory.buffer, ptr, length));
  }

  function headers(post, epoch, seq) {
    const fields = { 'X-Diskbloom': '1' };
    if (epoch) {
      fields['X-Diskbloom-Epoch'] = epoch;
      fields['X-Diskbloom-Pinned'] = '1';
    }
    if (post && key) fields['X-Diskbloom-Key'] = key;
    if (seq) {
      fields['X-Diskbloom-Writer'] = writer;
      fields['X-Diskbloom-Revision'] = String(seq);
    }
    return fields;
  }

  function deliver(status, bytes, view = false) {
    if (status === 409) options.reload();
    if (view && status === 404) {
      reply = encoder.encode('null');
      return reply.length;
    }
    if (!bytes?.length) {
      reply = encoder.encode('Cannot reach the scan. Make sure Diskbloom is still running.');
      return -reply.length;
    }
    reply = bytes;
    return status >= 200 && status < 300 ? bytes.length : -bytes.length;
  }

  function request(post, preserve, epochPtr, epochLen, pathPtr, pathLen) {
    const path = text(pathPtr, pathLen);
    const seq = post && path.startsWith('saved?') ? ++revision : 0;
    const fields = headers(post, text(epochPtr, epochLen), seq);
    if (preserve) fields['X-Diskbloom-Preserve-Pending'] = '1';
    const xhr = new XMLHttpRequest();
    xhr.open(post ? 'POST' : 'GET', `/api/${path}`, false);
    xhr.responseType = 'arraybuffer';
    try {
      for (const [field, value] of Object.entries(fields)) xhr.setRequestHeader(field, value);
      xhr.send();
    } catch (error) {
      if (error.name !== 'NetworkError') throw error;
      return deliver(0);
    }
    if (path.startsWith('delete?') && xhr.status === 202) active = null;
    return deliver(xhr.status, new Uint8Array(xhr.response), path.startsWith('view?'));
  }

  async function run(job, path) {
    try {
      // Default fetch mode preserves the POST Origin under the server's no-referrer policy.
      const response = await fetch(`/api/${path}`, {
        method: job.prepare ? 'POST' : 'GET', headers: job.headers,
        signal: job.controller.signal, redirect: 'error', cache: 'no-store',
      });
      job.bytes = new Uint8Array(await response.arrayBuffer());
      job.status = response.status;
    } catch (error) {
      if (job.controller.signal.aborted) return;
      job.status = 0;
    }
    if (active === job) options.wake();
  }

  function start(prepare, epochPtr, epochLen, pathPtr, pathLen) {
    // Replacing a preview reuses the server traversal; only an explicit cancel discards it.
    active?.controller.abort();
    const id = ++revision;
    active = {
      id, prepare, controller: new AbortController(),
      headers: headers(prepare, text(epochPtr, epochLen), id),
    };
    run(active, text(pathPtr, pathLen));
    return id;
  }

  function poll(id) {
    if (active?.id !== id) return deliver(412, encoder.encode('Request superseded'));
    if (active.status === undefined) return 0;
    const { status, bytes, prepare } = active;
    if (status === 200 || status === 0) active.bytes = null;
    else active = null;
    return deliver(status, bytes, !prepare);
  }

  function cancel(id) {
    if (active?.id !== id) return;
    const job = active;
    active = null;
    job.controller.abort();
    const path = job.prepare ? 'cancel-prepare' : 'cancel-timeline';
    fetch(`/api/${path}`, {
      method: job.prepare ? 'POST' : 'GET', headers: job.headers,
      redirect: 'error', cache: 'no-store', keepalive: true,
    }).then(response => {
      if (!response.ok && response.status !== 409) console.warn('Could not cancel request:', response.status);
    }, error => console.warn('Could not cancel request:', error));
  }

  return {
    attach(wasmExports) { memory = wasmExports.memory; },
    imports: {
      rpc_writable: () => key ? 1 : 0,
      rpc_request: request,
      rpc_start: start,
      rpc_poll: poll,
      rpc_cancel: cancel,
      rpc_read(ptr) {
        new Uint8Array(memory.buffer, ptr, reply.length).set(reply);
        reply = null;
      },
    },
  };
}

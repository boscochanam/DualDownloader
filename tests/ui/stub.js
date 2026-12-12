// Fake Tauri bridge for UI tests: records invoke() calls, lets the test push "tick" events.
window.__calls = [];
window.__respond = {};
let __tick = null;
window.__emit = p => __tick && __tick({payload: p});
window.__TAURI__ = {
  core: { invoke: async (cmd, args) => {
    window.__calls.push([cmd, args || {}]);
    const r = window.__respond[cmd];
    if (r && r.reject) throw r.reject;
    return r ? r.value : null;
  } },
  event: { listen: async (name, cb) => { if (name === 'tick') __tick = cb; } },
  window: { getCurrentWindow: () => ({ minimize() { window.__calls.push(['minimize', {}]); }, close() { window.__calls.push(['close', {}]); } }) },
  webview: { getCurrentWebview: () => ({ onDragDropEvent() {} }) },
};

// Web Bluetooth subset on top of the native AndroidBle bridge (MainActivity.Bridge).
// Covers exactly what the uDash panel uses: requestDevice, getDevices, gatt.connect,
// getPrimaryService, getCharacteristic, startNotifications, writeValueWithResponse,
// "characteristicvaluechanged" and "gattserverdisconnected" events.
(function () {
  if (!window.AndroidBle) return;
  const pending = {};
  let seq = 0;
  let chars = {};
  let current = null;

  function call(method, ...args) {
    return new Promise((res, rej) => {
      const id = ++seq;
      pending[id] = { res, rej };
      window.AndroidBle[method](id, ...args);
    });
  }

  window.__bleResolve = (id, ok, payload) => {
    const p = pending[id];
    if (!p) return;
    delete pending[id];
    if (ok) p.res(payload);
    else {
      const e = new Error(payload === "NotFoundError" ? "Anulowano wybór urządzenia" : payload);
      e.name = payload === "NotFoundError" ? "NotFoundError" : "NetworkError";
      p.rej(e);
    }
  };

  function b64ToView(b64) {
    const s = atob(b64);
    const u = new Uint8Array(s.length);
    for (let i = 0; i < s.length; i++) u[i] = s.charCodeAt(i);
    return new DataView(u.buffer);
  }

  function bytesToB64(data) {
    const u = data instanceof Uint8Array ? data : new Uint8Array(data.buffer || data);
    let s = "";
    for (let i = 0; i < u.length; i++) s += String.fromCharCode(u[i]);
    return btoa(s);
  }

  window.__bleNotify = (uuid, b64) => {
    const c = chars[uuid];
    if (c) c._emit(b64ToView(b64));
  };

  window.__bleDisconnected = () => {
    if (!current) return;
    current.gatt.connected = false;
    current._listeners.forEach(f => { try { f({ type: "gattserverdisconnected", target: current }); } catch (_) {} });
  };

  function makeChar(uuid) {
    const listeners = [];
    const c = {
      uuid,
      addEventListener(type, f) { if (type === "characteristicvaluechanged") listeners.push(f); },
      removeEventListener(type, f) { const i = listeners.indexOf(f); if (i >= 0) listeners.splice(i, 1); },
      _emit(view) { const ev = { target: { value: view } }; listeners.forEach(f => { try { f(ev); } catch (_) {} }); },
      startNotifications() { return call("enableNotify", uuid).then(() => c); },
      writeValueWithResponse(data) { return call("write", uuid, bytesToB64(data)).then(() => undefined); },
      writeValue(data) { return this.writeValueWithResponse(data); }
    };
    chars[uuid] = c; // a fresh object per connection, so old listeners never fire twice
    return c;
  }

  function makeDevice(info) {
    const service = {
      getCharacteristic: (u) => Promise.resolve(makeChar(String(u).toLowerCase()))
    };
    const server = { getPrimaryService: () => Promise.resolve(service), connected: true };
    const d = {
      id: info.id,
      name: info.name,
      _listeners: [],
      addEventListener(type, f) { if (type === "gattserverdisconnected") d._listeners.push(f); },
      gatt: {
        connected: false,
        connect() {
          chars = {};
          return call("connect", d.id).then(() => { d.gatt.connected = true; current = d; return server; });
        },
        disconnect() { window.AndroidBle.disconnect(); }
      }
    };
    return d;
  }

  function deviceFor(info) {
    if (current && current.id === info.id) return current;
    current = makeDevice(info);
    return current;
  }

  Object.defineProperty(navigator, "bluetooth", {
    configurable: true,
    value: {
      requestDevice: () => call("requestDevice").then(j => deviceFor(JSON.parse(j))),
      getDevices: () => call("getDevices").then(j => JSON.parse(j).map(deviceFor))
    }
  });
})();

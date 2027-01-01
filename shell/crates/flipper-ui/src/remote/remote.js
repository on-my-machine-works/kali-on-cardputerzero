// Shared browser side for the Kali CZ Web Remote Deck.
//
// Frames arrive as an 8-byte little-endian header (x, y, w, h) followed by
// `w * h * 2` bytes of native little-endian 16-bit RGB565 pixels (320x170).
// With w = 0 it is a heartbeat: x and y are the device's clock, h is 1 while its
// screen is off.
const FLIPPER_HEADER = 8;

class GreyBlitter {
  constructor(ctx, w, h) {
    this.ctx = ctx;
    this.lut = new Uint32Array(65536);
    for (let v = 0; v < 65536; v++) {
      const r = ((((v >> 11) & 0x1f) * 255 + 15) / 31) | 0;
      const g = ((((v >> 5) & 0x3f) * 255 + 31) / 63) | 0;
      const b = (((v & 0x1f) * 255 + 15) / 31) | 0;
      this.lut[v] = 0xff000000 | (b << 16) | (g << 8) | r;
    }
    this.resize(w, h);
  }
  resize(w, h) {
    this.img = this.ctx.createImageData(w, h);
    this.words = new Uint32Array(this.img.data.buffer);
  }
  draw(bytes, x, y, w, h) {
    if (this.img.width !== w || this.img.height !== h) this.resize(w, h);
    const words = this.words;
    const lut = this.lut;
    const n = w * h;
    for (let i = 0, j = 0; i < n; i++, j += 2) {
      words[i] = lut[bytes[j] | (bytes[j + 1] << 8)];
    }
    this.ctx.putImageData(this.img, x, y);
  }
}

const FLIPPER_DEADLINE_MS = 3000;

// Tells the device whose keys to let go of when this page disappears.
const FLIPPER_VIEWER = '?viewer=' + crypto.getRandomValues(new Uint32Array(1))[0];

// The device's clock at the last heartbeat. Null while there is no live stream.
let flipperClock = null;
function flipperNow() {
  return (flipperClock.device + Math.round(performance.now() - flipperClock.at)) >>> 0;
}

function flipperStream(onFrame, onStatus, onDark) {
  const say = (text, ok) => { if (onStatus) onStatus(text, ok); };
  let ctl = null;
  let heard = 0;
  setInterval(() => {
    if (ctl && performance.now() - heard > FLIPPER_DEADLINE_MS) ctl.abort();
  }, 250);
  (async () => {
    say('connecting');
    for (;;) {
      let live = false;
      ctl = new AbortController();
      heard = performance.now();
      try {
        const res = await fetch('stream' + FLIPPER_VIEWER, { signal: ctl.signal, cache: 'no-store' });
        if (!res.ok || !res.body) throw new Error('stream ' + res.status);
        const reader = res.body.getReader();
        let buf = new Uint8Array(0);
        for (;;) {
          const { done, value } = await reader.read();
          if (done) break;
          heard = performance.now();
          if (!live) {
            live = true;
            say('connected', true);
          }
          const merged = new Uint8Array(buf.length + value.length);
          merged.set(buf);
          merged.set(value, buf.length);
          buf = merged;
          for (;;) {
            if (buf.length < FLIPPER_HEADER) break;
            const head = new DataView(buf.buffer, buf.byteOffset, FLIPPER_HEADER);
            const x = head.getUint16(0, true), y = head.getUint16(2, true);
            const w = head.getUint16(4, true), h = head.getUint16(6, true);
            const need = FLIPPER_HEADER + w * h * 2;
            if (buf.length < need) break;
            if (w !== 0 && h !== 0) onFrame(buf.subarray(FLIPPER_HEADER, need), x, y, w, h);
            else {
              flipperClock = { device: (x | (y << 16)) >>> 0, at: performance.now() };
              if (onDark) onDark(h === 1);
            }
            buf = buf.subarray(need);
          }
        }
      } catch (e) {
        // Reconnect automatically after timeout or restart.
      }
      ctl = null;
      flipperClock = null;
      say('no signal', false);
      await new Promise(r => setTimeout(r, 1000));
    }
  })();
}

// Icons for the top bar, drawn in the text colour so they follow its hover tone.
const FLIPPER_ICONS = {
  full: '<svg viewBox="0 0 16 16" width="16" height="16" aria-hidden="true"><path fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" d="M2 6V2h4M10 2h4v4M14 10v4h-4M6 14H2v-4"/></svg>',
  out: '<svg viewBox="0 0 16 16" width="16" height="16" aria-hidden="true"><path fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round" d="M6 2H3v12h3M10 4.5 13.5 8 10 11.5M13.5 8H6"/></svg>',
  screen: '<svg viewBox="0 0 16 16" width="16" height="16" aria-hidden="true"><g fill="none" stroke="currentColor" stroke-width="1.6"><rect x="1.8" y="2.3" width="12.4" height="11.4" rx="1.6"/><rect x="4.6" y="4.6" width="6.8" height="3.8"/></g><path fill="currentColor" d="M4 10.5h2v1.4H4zM7 10.5h2v1.4H7zM10 10.5h2v1.4h-2z"/></svg>',
  terminal: '<svg viewBox="0 0 16 16" width="16" height="16" aria-hidden="true"><g fill="none" stroke="currentColor" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round"><rect x="1" y="2" width="14" height="12" rx="2"/><path d="M4 5.5 6.5 8 4 10.5M8.5 10.5H12"/></g></svg>',
  desktop: '<svg viewBox="0 0 16 16" width="16" height="16" aria-hidden="true"><g fill="none" stroke="currentColor" stroke-width="1.6" stroke-linecap="round"><rect x="1.5" y="2.3" width="13" height="8.7" rx="1.2"/><path d="M5.5 14h5M8 11.2V14"/></g></svg>',
  fit: '<svg viewBox="0 0 16 16" width="16" height="16" aria-hidden="true"><path fill="none" stroke="currentColor" stroke-width="1.7" stroke-linecap="round" stroke-linejoin="round" d="M2 6V2h4M2 2l4 4M14 10v4h-4M14 14l-4-4M10 2h4v4M14 2l-4 4M6 14H2v-4M2 14l4-4"/></svg>',
  apps: '<svg viewBox="0 0 16 16" width="16" height="16" aria-hidden="true"><g fill="currentColor"><rect x="2" y="2" width="5" height="5" rx="1"/><rect x="9" y="2" width="5" height="5" rx="1"/><rect x="2" y="9" width="5" height="5" rx="1"/><rect x="9" y="9" width="5" height="5" rx="1"/></g></svg>',
  tunnel: '<svg viewBox="0 0 16 16" width="16" height="16" aria-hidden="true"><g fill="none" stroke="currentColor" stroke-width="1.6" stroke-linecap="round" stroke-linejoin="round"><path d="M8 1.8 13.2 4v4.1c0 3.2-2.2 5.3-5.2 6.1-3-.8-5.2-2.9-5.2-6.1V4Z"/><path d="M5.8 8.2 7.4 9.8 10.5 6.5"/></g></svg>',
};

// A top-bar button: an icon, and a label that a phone leaves out.
function flipperNavButton(id, icon, label) {
  const b = document.createElement('button');
  b.type = 'button';
  b.className = 'nav-btn';
  if (id) b.id = id;
  b.title = label;
  b.setAttribute('aria-label', label);
  b.innerHTML = `${FLIPPER_ICONS[icon]}<span class="wide">${label}</span>`;
  return b;
}

// The top bar: the name, the pages, and on the right whatever the page
// passes in `side`, then Log out. On a phone the labels fold to icons, so the
// buttons keep their size and stay easy to tap.
function flipperTabs(side) {
  const style = document.createElement('style');
  style.textContent = `
    nav.tabs {
      position: fixed; top: 0; left: 0; right: 0; z-index: 10; height: 48px;
      display: flex; align-items: center; gap: 8px; padding: 0 12px;
      background: #0c1c3a; border-bottom: 1px solid #22385c;
      font: 600 14px system-ui, sans-serif; user-select: none; box-sizing: border-box;
    }
    /* The name and the tabs stand as tall as the buttons on the right. */
    nav.tabs .kali-pill {
      flex: none; display: inline-flex; align-items: center; height: 34px;
      padding: 0 12px; box-sizing: border-box; border: 1px solid #38bcff; border-radius: 6px;
      background: #2c84f5; color: #fff;
      font: 700 12px monospace; letter-spacing: .06em; white-space: nowrap;
    }
    nav.tabs > a {
      flex: none; display: inline-flex; align-items: center; gap: 6px; height: 34px;
      padding: 0 10px; box-sizing: border-box; border-radius: 6px; white-space: nowrap;
      color: #8098b9; text-decoration: none; border: 1px solid transparent;
    }
    nav.tabs > a:hover { background: rgba(56, 188, 255, .14); color: #ebf3ff; }
    nav.tabs > a.here, nav.tabs > a.here:hover { background: #1c4280; color: #38bcff; border-color: #2c84f5; }
    nav.tabs > .tabs-side {
      margin-left: auto; display: flex; align-items: center; gap: 8px;
      min-width: 0; flex: 0 1 auto; color: #8098b9; font-size: 12px; font-weight: 400;
    }
    /* Text in the side may shrink and end in dots; its buttons may not. */
    nav.tabs > .tabs-side > :not(.nav-btn) {
      min-width: 0; overflow: hidden; text-overflow: ellipsis; white-space: nowrap;
    }
    nav.tabs .nav-btn {
      flex: none; display: inline-flex; align-items: center; justify-content: center; gap: 6px;
      min-width: 36px; height: 34px; padding: 0 10px; box-sizing: border-box;
      font: 600 12px system-ui, sans-serif; color: #ebf3ff; cursor: pointer;
      background: #14223a; border: 1px solid #22385c; border-radius: 6px;
      touch-action: manipulation;
    }
    nav.tabs .nav-btn:hover { border-color: #38bcff; color: #38bcff; }
    nav.tabs .nav-btn[aria-pressed="true"] { background: #2c84f5; border-color: #8fd0ff; color: #fff; }
    nav.tabs > a svg { flex: none; }
    @media (max-width: 900px) {
      nav.tabs { gap: 6px; padding: 0 8px; }
      nav.tabs .wide { display: none; }
      nav.tabs > a { padding: 0; width: 36px; justify-content: center; }
      nav.tabs .kali-pill { padding: 0 8px; }
      nav.tabs .nav-btn { padding: 0; width: 36px; }
    }
    @media (max-width: 390px) {
      nav.tabs .kali-pill { display: none; }
      nav.tabs, nav.tabs > .tabs-side { gap: 4px; }
    }
    body { padding-top: 48px; box-sizing: border-box; }
  `;
  document.head.appendChild(style);

  const nav = document.createElement('nav');
  nav.className = 'tabs';
  const badge = document.createElement('span');
  badge.className = 'kali-pill';
  badge.innerHTML = 'KALI<span class="wide">&nbsp;CYBERDECK</span>';
  badge.title = 'Kali Cyberdeck on CardputerZero';
  nav.appendChild(badge);
  const at = location.pathname.replace(/\.html$/, '');
  const pages = [
    ['./', 'screen', 'Screen', !/\/(apps|desktop|terminal)$/.test(at)],
    ['terminal', 'terminal', 'Terminal', /\/terminal$/.test(at)],
    ['desktop', 'desktop', 'Desktop', /\/desktop$/.test(at)],
    ['apps', 'apps', 'App Deck', /\/apps$/.test(at)],
  ];
  for (const [href, icon, label, here] of pages) {
    const a = document.createElement('a');
    a.href = href;
    a.title = label;
    a.setAttribute('aria-label', label);
    a.innerHTML = `${FLIPPER_ICONS[icon]}<span class="wide">${label}</span>`;
    if (here) a.className = 'here';
    nav.appendChild(a);
  }
  if (!side) side = document.createElement('div');
  side.classList.add('tabs-side');
  // Log out ends this browser's login. The PIN stays as it is.
  const out = flipperNavButton('', 'out', 'Log out');
  out.addEventListener('click', async () => {
    try { await fetch('logout', { method: 'POST' }); } catch (e) { /* reloads anyway */ }
    if (window.BroadcastChannel) new BroadcastChannel('cz-logout').postMessage('logout');
    location.reload();
  });
  side.appendChild(out);
  nav.appendChild(side);
  document.body.prepend(nav);
}

// A sudo response is one HTTPS request, separate from the key queue and screen.
// Every retry is a new question. Never resend an answer after a network error.
function flipperApprovals(releaseKeys) {
  if (location.protocol !== 'https:' || !window.isSecureContext) return () => false;
  const box = document.createElement('dialog');
  box.id = 'cz-approval';
  box.setAttribute('aria-labelledby', 'cz-action');
  box.innerHTML = `
    <style>
      #cz-approval { box-sizing:border-box; width:min(360px,94vw); padding:20px; border:1px solid #354965;
        color:#ebf3ff; background:#0d1626; border-radius:14px; box-shadow:0 12px 50px #0008;
        font:14px/1.4 system-ui,sans-serif; color-scheme:dark; }
      #cz-approval::backdrop { background:#030712bc }
      #cz-approval h2 { margin:0 0 4px; padding:0; color:#fff; font:bold 19px system-ui; background:none }
      #cz-approval p { margin:0 0 14px; color:#aabed6 }
      #cz-approval input { box-sizing:border-box; width:100%; margin:6px 0 12px; padding:10px 12px;
        background:#060b14; color:#fff; border:1px solid #516782; border-radius:7px; font:16px system-ui }
      #cz-approval input:focus { outline:2px solid #38bcff; outline-offset:1px }
      #cz-approval footer { display:flex; justify-content:end; gap:10px }
      #cz-approval button { padding:9px 16px; font:600 14px system-ui; border-radius:7px; cursor:pointer;
        background:transparent; color:#dfeaff; border:1px solid #415777 }
      #cz-approval button[type=submit] { background:#38bcff; border-color:#38bcff; color:#031327 }
      #cz-approval button:disabled { opacity:.55 }
      #cz-approval p.problem { color:#ff8793 }
    </style>
    <form method="dialog" autocomplete="off">
      <h2 id="cz-action"></h2>
      <p role="status"></p>
      <label>Device login password<input type="password" required autofocus autocomplete="off"
        autocapitalize="off" spellcheck="false"></label>
      <footer><button type="button">Cancel</button><button type="submit"></button></footer>
    </form>`;
  document.body.append(box);
  const input = box.querySelector('input');
  const info = box.querySelector('p');
  const cancel = box.querySelector('button');
  const ok = box.querySelector('[type=submit]');
  let current = null;
  let sent = false;
  let blockUntil = 0;
  const close = () => {
    input.value = '';
    current = null;
    if (box.open) {
      box.close();
      blockUntil = performance.now() + 250;
    }
  };
  const message = (text, bad = false) => {
    info.textContent = text;
    info.classList.toggle('problem', bad);
  };
  // Never return the keyboard to the shared screen mid-password.
  function ended() {
    if (!box.open || sent) { close(); return; }
    input.value = '';
    current = null;
    input.disabled = ok.disabled = true;
    cancel.textContent = 'Close';
    message('Request ended or connection lost. Your entry was cleared.');
  }
  const events = new EventSource('/sudo/events');
  events.onmessage = event => {
    const q = JSON.parse(event.data);
    if (!q) { ended(); return; }
    if (q.id === current) return;
    current = q.id;
    input.value = '';
    sent = input.disabled = ok.disabled = cancel.disabled = false;
    box.querySelector('h2').textContent = q.title;
    ok.textContent = q.verb;
    message(q.retry ? 'Incorrect password. Try again.' : 'Approve only if you requested this action.', q.retry);
    cancel.textContent = 'Cancel';
    if (!box.open) {
      if (releaseKeys) releaseKeys();
      box.showModal();
    }
    input.focus();
  };
  events.onerror = ended;
  addEventListener('pagehide', () => { events.close(); close(); });
  addEventListener('pageshow', event => { if (event.persisted) location.reload(); });
  async function answer(abort) {
    if (!current && abort) close();
    if (!current || sent) return;
    const id = current;
    const body = new TextEncoder().encode(abort ? '' : input.value);
    if (!abort && (!body.length || body.length > 255)) {
      body.fill(0);
      message('Enter a password of up to 255 bytes.', true);
      return;
    }
    sent = input.disabled = ok.disabled = cancel.disabled = true;
    input.value = '';
    message(abort ? 'Cancelling…' : 'Checking password…');
    try {
      const result = await fetch(abort ? '/sudo/cancel' : '/sudo/answer', {
        method:'POST', headers:{'X-CZ-Request':id}, body, redirect:'error', cache:'no-store'
      });
      if (current !== id) return;
      if (result.ok || result.status === 409) close();
      else throw new Error();
    } catch {
      if (current !== id) return;
      message('No confirmation. Check the device screen before trying again.', true);
      sent = input.disabled = ok.disabled = cancel.disabled = false;
    } finally { body.fill(0); }
  }
  box.querySelector('form').onsubmit = event => { event.preventDefault(); answer(false); };
  box.oncancel = event => { event.preventDefault(); answer(true); };
  cancel.onclick = () => answer(true);
  return () => box.open || performance.now() < blockUntil;
}

// Tunnel / VPN profile paste & .conf/.json/.yml dropzone for tethered Web KVM users.
function flipperTunnelDropzone(releaseKeys) {
  const box = document.createElement('dialog');
  box.id = 'cz-tunnel-dlg';
  box.setAttribute('aria-labelledby', 'cz-tunnel-title');
  box.innerHTML = `
    <style>
      #cz-tunnel-dlg { box-sizing:border-box; width:min(440px,94vw); padding:18px; border:1px solid #354965;
        color:#ebf3ff; background:#0d1626; border-radius:14px; box-shadow:0 12px 50px #0008;
        font:13px/1.4 system-ui,sans-serif; color-scheme:dark; }
      #cz-tunnel-dlg::backdrop { background:#030712bc }
      #cz-tunnel-dlg h2 { margin:0 0 4px; color:#fff; font:700 17px system-ui }
      #cz-tunnel-dlg .tz-sub { margin:0 0 10px; color:#8fa8c7; font-size:12px }
      #cz-tunnel-dlg .tz-state { margin:0 0 10px; padding:7px 10px; background:#08101d; border:1px solid #22385c;
        border-radius:7px; font:600 12px monospace; color:#8fd0ff; white-space:nowrap; overflow:hidden; text-overflow:ellipsis }
      #cz-tunnel-dlg select { padding:7px; min-width:0; max-width:100%; color:inherit; background:#08101d; border:1px solid #415777; border-radius:7px }
      #cz-tunnel-dlg #tz-profile { flex:1 }
      #cz-tunnel-dlg summary { margin-bottom:10px; cursor:pointer; color:#8fd0ff }
      #cz-tunnel-dlg .tz-drop { display:block; margin:0 0 10px; padding:10px 12px; text-align:center;
        border:1.5px dashed #3e5b82; border-radius:8px; background:#091220; color:#b6cae3; cursor:pointer }
      #cz-tunnel-dlg .tz-drop.over, #cz-tunnel-dlg .tz-drop:hover { border-color:#38bcff; color:#fff; background:#10203a }
      #cz-tunnel-dlg .tz-drop input { display:none }
      #cz-tunnel-dlg textarea { box-sizing:border-box; width:100%; height:108px; margin:0 0 10px; padding:9px 10px;
        background:#060b14; color:#ebf3ff; border:1px solid #415777; border-radius:7px;
        font:12px/1.35 ui-monospace,SFMono-Regular,Consolas,monospace; resize:vertical }
      #cz-tunnel-dlg .tz-row { display:flex; align-items:center; gap:10px; margin:0 0 10px; flex-wrap:wrap }
      #cz-tunnel-dlg .tz-name { flex:1 1 160px; box-sizing:border-box; padding:7px 10px;
        background:#060b14; color:#fff; border:1px solid #415777; border-radius:7px; font:13px system-ui }
      #cz-tunnel-dlg textarea:focus, #cz-tunnel-dlg .tz-name:focus { outline:2px solid #38bcff; outline-offset:1px }
      #cz-tunnel-dlg .tz-msg { min-height:18px; margin:0 0 10px; font-size:12px; color:#7ee2a8 }
      #cz-tunnel-dlg .tz-msg.problem { color:#ff8793 }
      #cz-tunnel-dlg footer { display:flex; justify-content:end; gap:10px }
      #cz-tunnel-dlg button { padding:8px 14px; font:600 13px system-ui; border-radius:7px; cursor:pointer;
        background:transparent; color:#dfeaff; border:1px solid #415777 }
      #cz-tunnel-dlg button[type=submit] { background:#38bcff; border-color:#38bcff; color:#031327 }
      #cz-tunnel-dlg button:disabled { opacity:.55 }
    </style>
    <form method="dialog" autocomplete="off">
      <h2 id="cz-tunnel-title">Tunnel</h2>
      <div class="tz-state" id="tz-state">Checking connection…</div>
      <div class="tz-row">
        <select id="tz-scene" aria-label="Scene"><option value="sidekick">Sidekick</option><option value="shield" selected>Shield</option><option value="travel-router">Travel Router</option><option value="dropbox">Dropbox</option><option value="surgical">Surgical</option><option value="iot-tap">IoT-Tap</option></select>
        <select id="tz-profile" aria-label="Profile"><option value="">Choose profile</option></select>
      </div>
      <div class="tz-row">
        <label>Storage <select id="tz-storage"><option value="ephemeral">RAM</option><option value="persistent">Disk</option></select></label>
        <button type="button" data-action="save" disabled>Save to disk</button>
        <button type="button" data-action="start" disabled>Start</button>
        <button type="button" data-action="verify" disabled>Verify</button>
        <button type="button" data-action="off" disabled>OFF</button>
      </div>
      <details id="tz-import"><summary>Import a profile over HTTPS</summary>
      <label class="tz-drop" id="tz-drop">
        <span>Drop <b>.conf / .json / .yml</b> here or click to choose file</span>
        <input type="file" id="tz-file" accept=".conf,.json,.yml,.yaml,.txt">
      </label>
      <textarea id="tz-payload" spellcheck="false" autocapitalize="off"
        placeholder="Paste [Interface]/[Peer], socks5://, http://, ssh://, ss://, vless://, trojan://, hy2://, ligolo://, or tailscale://"></textarea>
      <div class="tz-row">
        <input type="text" class="tz-name" id="tz-name" maxlength="64" spellcheck="false"
          placeholder="Profile name (optional, e.g. hotel-wg)">
        <button type="submit" id="tz-submit">Import Profile</button>
      </div>
      </details>
      <p class="tz-msg" id="tz-msg" role="status"></p>
      <footer>
        <button type="button" id="tz-close">Close</button>
      </footer>
    </form>`;
  document.body.append(box);
  const stateEl = box.querySelector('#tz-state');
  const dropEl = box.querySelector('#tz-drop');
  const fileEl = box.querySelector('#tz-file');
  const payloadEl = box.querySelector('#tz-payload');
  const nameEl = box.querySelector('#tz-name');
  const storage = box.querySelector('#tz-storage');
  const profile = box.querySelector('#tz-profile');
  const scene = box.querySelector('#tz-scene');
  const actions = box.querySelectorAll('[data-action]');
  let timer, busy = false, state = null, generation = 0, inRam = new Set();
  const msgEl = box.querySelector('#tz-msg');
  const closeBtn = box.querySelector('#tz-close');
  const submitBtn = box.querySelector('#tz-submit');
  let blockUntil = 0;

  const say = (text, bad = false) => {
    msgEl.textContent = text;
    msgEl.classList.toggle('problem', bad);
  };
  const close = () => {
    if (box.open) {
      box.close();
      blockUntil = performance.now() + 250;
    }
  };
  function controls() {
    // Sidekick can use the proxy of this computer. The other scenes need a profile.
    const needsProfile = scene.value !== 'sidekick';
    profile.options[0].text = needsProfile ? 'Choose profile' : 'Auto (proxy of this computer)';
    for (const button of actions) {
      const action = button.dataset.action;
      button.disabled = busy || !state || (action === 'start' && needsProfile && !profile.value)
        || (action === 'save' && !inRam.has(profile.value))
        || (action === 'verify' && !state.active)
        || (action === 'off' && !state.active && state.badge !== 'KILL');
    }
    submitBtn.disabled = busy || location.protocol !== 'https:';
  }
  profile.onchange = scene.onchange = controls;
  async function refreshStatus(list = true, selected = profile.value, keepScene = false) {
    const id = ++generation;
    clearTimeout(timer);
    try {
      const r = await fetch(list ? 'tunnel/status' : 'tunnel/state', {cache:'no-store'});
      if (!r.ok) throw new Error(r.status === 403 ? 'Use HTTPS or USB mode' : 'Check PIN login');
      const data = await r.json();
      if (id !== generation || !box.open) return;
      const st = data.state;
      if (typeof st?.active !== 'boolean') throw new Error('Status unavailable');
      state = st;
      stateEl.textContent = [st.badge || st.status || 'OFF', st.scene, st.profile].filter(Boolean).join(' · ');
      if (list) {
        profile.replaceChildren(new Option('Choose profile', ''));
        inRam = new Set();
        for (const p of data.profiles) {
          if (!p.name) continue;
          const ram = p.storage === 'ephemeral';
          if (ram) inRam.add(p.name);
          profile.add(new Option(p.name + ' · ' + p.engine + (ram ? ' · RAM' : ''), p.name));
        }
        profile.value = selected || st.profile || '';
        if (profile.selectedIndex < 0) profile.selectedIndex = 0;
        if (!keepScene && [...scene.options].some(o => o.value === st.scene)) scene.value = st.scene;
        box.querySelector('#tz-import').open = !data.profiles.length;
      }
    } catch (e) {
      if (id !== generation) return;
      stateEl.textContent = e.message;
      state = null;
    } finally {
      if (id === generation && box.open) {
        controls();
        if (state) timer = setTimeout(() => refreshStatus(false), 3000);
      }
    }
  }
  for (const button of actions) button.onclick = async () => {
    if (busy) return;
    const action = button.dataset.action;
    if (action === 'start' && !confirm('Changing the tunnel can disconnect this browser. Continue?')) return;
    if (action === 'off' && !confirm('Stop the tunnel and release its kill-switch?')) return;
    busy = true;
    controls();
    say('Working…');
    try {
      const r = await fetch('tunnel/control', {
        method:'POST', headers:{'Content-Type':'application/json'},
        body:JSON.stringify({action, scene:scene.value, profile:profile.value, storage:storage.value})
      });
      if (!r.ok) throw new Error();
      const res = await r.json();
      say(res.said || (res.ok ? 'Exit ' + res.exit_ip + ' · ' + res.latency_ms + ' ms · DNS ' + res.dns
                             : 'Verification failed.'), !res.ok);
    } catch {
      say('Connection interrupted. Check the device before retrying.', true);
    } finally {
      busy = false;
      if (box.open) refreshStatus(action === 'save', profile.value, true);
    }
  };
  box.onclose = () => {
    ++generation;
    clearTimeout(timer);
    payloadEl.value = '';
    nameEl.value = '';
    state = null;
    controls();
  };
  function loadFile(file) {
    if (!file) return;
    if (file.size > 24576) {
      say('File exceeds 24 KB limit.', true);
      return;
    }
    const reader = new FileReader();
    reader.onload = () => {
      payloadEl.value = String(reader.result || '');
      if (!nameEl.value.trim()) {
        const stem = file.name.replace(/\.[^.]+$/, '').replace(/[^A-Za-z0-9_.-]+/g, '-').replace(/^[-.]+|[-.]+$/g, '');
        if (stem) nameEl.value = stem.slice(0, 64);
      }
      say(`Loaded ${file.name} (${file.size} B).`);
    };
    reader.readAsText(file);
  }
  dropEl.addEventListener('dragover', e => { e.preventDefault(); dropEl.classList.add('over'); });
  dropEl.addEventListener('dragleave', () => dropEl.classList.remove('over'));
  dropEl.addEventListener('drop', e => {
    e.preventDefault();
    dropEl.classList.remove('over');
    if (e.dataTransfer && e.dataTransfer.files && e.dataTransfer.files[0]) loadFile(e.dataTransfer.files[0]);
  });
  fileEl.addEventListener('change', () => {
    if (fileEl.files && fileEl.files[0]) loadFile(fileEl.files[0]);
    fileEl.value = '';
  });
  box.querySelector('form').onsubmit = async e => {
    e.preventDefault();
    if (location.protocol !== 'https:') {
      say('Enable HTTPS in Web KVM before uploading tunnel credentials.', true);
      return;
    }
    const payload = payloadEl.value.trim();
    if (!payload) {
      say('Paste a URI or drop a config file first.', true);
      return;
    }
    if (busy) return;
    busy = true;
    controls();
    say('Importing profile…');
    try {
      const r = await fetch('tunnel/import', {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({
          payload,
          name: nameEl.value.trim(),
          storage: storage.value,
        }),
        cache: 'no-store',
      });
      const res = await r.json();
      if (res.ok) {
        payloadEl.value = '';
        say(`Imported '${res.name}' (${res.storage}, engine=${res.engine || '-'}).`);
        if (box.open) await refreshStatus(true, res.name);
      } else {
        say(res.said || 'Import failed.', true);
      }
    } catch {
      say('Network error while importing profile.', true);
    } finally {
      busy = false;
      controls();
    }
  };
  closeBtn.onclick = close;
  box.oncancel = e => { e.preventDefault(); close(); };
  return {
    open() {
      if (releaseKeys) releaseKeys();
      say('');
      if (!box.open) box.showModal();
      controls();
      refreshStatus();
      scene.focus();
    },
    isOpen: () => box.open || performance.now() < blockUntil,
  };
}

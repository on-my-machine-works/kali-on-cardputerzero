// Shared browser side for the Kali CZ Web Remote Deck.
//
// Frames arrive as an 8-byte little-endian header (x, y, w, h) followed by
// `w * h * 2` bytes of native little-endian 16-bit RGB565 pixels (320x170).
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

function flipperStream(onFrame, onStatus) {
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
        const res = await fetch('stream', { signal: ctl.signal, cache: 'no-store' });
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
            buf = buf.subarray(need);
          }
        }
      } catch (e) {
        // Reconnect automatically after timeout or restart.
      }
      ctl = null;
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
  desktop: '<svg viewBox="0 0 16 16" width="16" height="16" aria-hidden="true"><g fill="none" stroke="currentColor" stroke-width="1.6" stroke-linecap="round"><rect x="1.5" y="2.3" width="13" height="8.7" rx="1.2"/><path d="M5.5 14h5M8 11.2V14"/></g></svg>',
  fit: '<svg viewBox="0 0 16 16" width="16" height="16" aria-hidden="true"><path fill="none" stroke="currentColor" stroke-width="1.7" stroke-linecap="round" stroke-linejoin="round" d="M2 6V2h4M2 2l4 4M14 10v4h-4M14 14l-4-4M10 2h4v4M14 2l-4 4M6 14H2v-4M2 14l4-4"/></svg>',
  apps: '<svg viewBox="0 0 16 16" width="16" height="16" aria-hidden="true"><g fill="currentColor"><rect x="2" y="2" width="5" height="5" rx="1"/><rect x="9" y="2" width="5" height="5" rx="1"/><rect x="2" y="9" width="5" height="5" rx="1"/><rect x="9" y="9" width="5" height="5" rx="1"/></g></svg>',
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
    @media (max-width: 640px) {
      nav.tabs { gap: 6px; padding: 0 8px; }
      nav.tabs .wide { display: none; }
      nav.tabs > a { padding: 0; width: 36px; justify-content: center; }
      nav.tabs .kali-pill { padding: 0 8px; }
      nav.tabs .nav-btn { padding: 0; width: 36px; }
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
    ['./', 'screen', 'Screen', !/\/(apps|desktop)$/.test(at)],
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
    location.reload();
  });
  side.appendChild(out);
  nav.appendChild(side);
  document.body.prepend(nav);
}

// Internal stage. Keep compositor packets separate from the narration clock.
const fs = require('node:fs');
const path = require('node:path');
const { createHash } = require('node:crypto');
const { fileURLToPath } = require('node:url');
const plan = JSON.parse(fs.readFileSync('plan.json'));
const { chromium } = require(process.env.WALKTHROUGH_PLAYWRIGHT || require.resolve('playwright', { paths: [plan.root] }));
const css = fs.readFileSync('brand.css', 'utf8');
const viewport = { width: 1280, height: 800 };
const jpeg = { type: 'jpeg', quality: 92 };
const options = { viewport, deviceScaleFactor: 1.5, serviceWorkers: 'block' };
const local = url => ['127.0.0.1', 'localhost', '[::1]'].includes(new URL(url).hostname);

// A fallback font changes the layout, so name it instead of filming it.
async function fonts(page) {
  const failed = await page.evaluate(async () => {
    await document.fonts.ready;
    return [...document.fonts].filter(f => f.status === 'error').map(f => f.family);
  });
  if (failed.length) throw Error('Font did not load: ' + [...new Set(failed)].join(', '));
}

async function cards(browser) {
  const page = await browser.newPage(options);
  await page.setContent(`<style>
    body { margin:0; height:100vh; background:var(--bg); color:var(--ink);
      display:grid; place-items:center; font:500 28px var(--font-display) }
    main { width:84%; padding:64px; box-sizing:border-box; background:var(--surface);
      border-radius:var(--radius-panel); border:1px solid var(--line) }
    header { display:flex; align-items:center; gap:16px }
    img { width:56px; height:56px; object-fit:contain }
    h1 { font:500 80px/1.12 var(--font-display); letter-spacing:-.05em; margin:76px 0;
      color:var(--verdict); text-wrap:balance }
    footer { border-top:1px solid var(--line-strong); padding-top:24px; color:var(--ink-muted);
      font:600 16px var(--font-mono); letter-spacing:.08em; text-transform:uppercase }
  </style><main><header><img><span></span></header><h1></h1><footer></footer></main>`);
  await page.addStyleTag({ content: css });
  const theme = await page.evaluate(async ({ mark, project, disclosure }) => {
    const logo = document.querySelector('img');
    logo.src = mark;
    await logo.decode();
    document.querySelector('span').textContent = project;
    document.querySelector('footer').textContent = disclosure;
    const style = getComputedStyle(document.documentElement);
    return Object.fromEntries(['ink','surface','action','line','font-body','radius-chip'].map(role =>
      [role, style.getPropertyValue('--' + role).trim()]));
  }, plan);
  for (const card of ['intro', 'outro']) {
    await page.evaluate(title => { document.querySelector('h1').textContent = title; }, plan[card]);
    await fonts(page);
    await page.evaluate(() => {
      if (document.body.scrollHeight > innerHeight || document.body.scrollWidth > innerWidth)
        throw Error('Card overflows the viewport. Shorten the title or disclosure.');
    });
    await page.screenshot({ ...jpeg, path: card + '.jpg' });
  }
  await page.close();
  return theme;
}

async function overlay(page, beat, theme) {
  await page.waitForLoadState('domcontentloaded');
  if (page.url().startsWith('file:')) await page.addStyleTag({ content: css });
  // Isolate decorations from the page's selectors and event handlers.
  await page.evaluate(({ pill, theme, fallback }) => {
    if (!document.querySelector('#cas-walkthrough')) {
      const host = document.createElement('div');
      host.id = 'cas-walkthrough';
      host.style.cssText = 'all:initial;position:fixed;inset:0;z-index:2147483647;pointer-events:none';
      document.documentElement.append(host);
      const root = host.attachShadow({ mode: 'open' });
      root.innerHTML = `<style>
        * { position:absolute; box-sizing:border-box; pointer-events:none }
        #pill { bottom:24px; left:24px; padding:10px 16px; background:${theme.surface};
          color:${theme.ink}; border:1px solid ${theme.line}; border-left:4px solid ${theme.action};
          border-radius:${theme['radius-chip']}; font:600 16px ${theme['font-body']} }
        #light { outline:3px solid ${theme.action}; outline-offset:4px; border-radius:${theme['radius-chip']} }
        #ring { border:3px solid ${theme.action}; border-radius:50%; width:32px; height:32px;
          top:-16px; left:-16px }
      </style><div id="pill"></div><div id="light" hidden></div>
      <div id="pointer"><div id="ring" hidden></div>
        <svg width="23" height="29" viewBox="0 0 23 29">
          <path fill="${theme.ink}" stroke="${theme.surface}" stroke-width="2" stroke-linejoin="round"
            d="M1 1L21 17L12 18L17 26L12 28L7 19L1 25Z"/>
        </svg>
      </div>`;
      const [x, y] = JSON.parse(sessionStorage.getItem('cas-walkthrough.cursor') || 'null') || fallback;
      root.querySelector('#pointer').style.cssText = `left:${x}px;top:${y}px`;
    }
    const root = document.querySelector('#cas-walkthrough').shadowRoot;
    root.querySelector('#pill').textContent = pill;
    root.querySelector('#light').hidden = true;
    root.querySelector('#ring').hidden = true;
    if (/\b(Reconnecting|Service Unavailable|Bad Gateway)\b/i.test(document.body.innerText))
      throw Error('Page is not ready');
  }, { pill: beat.chapter_pill, theme, fallback: beat.cursor });
  await fonts(page);
}

// Check the whole semantic container, including corners, clipping ancestors,
// a foreground layer and our own pointer-transparent controls.
async function frame(locator, label, position, click) {
  return locator.evaluate((el, { label, position, click }) => {
    const r = el.getBoundingClientRect();
    const root = document.querySelector('#cas-walkthrough').shadowRoot;
    const pointer = root.querySelector('#pointer');
    const fail = reason => { throw Error(`${label} ${reason} at ${JSON.stringify(r)}`); };
    if (!el.checkVisibility({ opacityProperty: true, visibilityProperty: true }) ||
        r.width <= 0 || r.height <= 0 || r.left < 16 || r.top < 16 ||
        r.right > innerWidth - 16 || r.bottom > innerHeight - 16) fail('outside safe viewport');
    if (position) {
      const x = r.right + 48 < innerWidth ? r.right + 20 : r.left - 44;
      const y = Math.min(r.top + r.height / 2, innerHeight - 36);
      if (x < 0) fail('has no safe pointer position');
      pointer.style.cssText = `left:${x}px;top:${y}px`;
      sessionStorage.setItem('cas-walkthrough.cursor', JSON.stringify([x, y]));
    }
    const intersects = b => r.left < b.right && r.right > b.left && r.top < b.bottom && r.bottom > b.top;
    for (const selector of ['#pill', 'svg']) {
      if (intersects(root.querySelector(selector).getBoundingClientRect())) fail('covered by ' + selector);
    }
    const check = document.createElement('style');
    // Click-through veils, including generated backgrounds, can still hide the scene.
    check.textContent = '*:not(#cas-walkthrough),*::before,*::after{pointer-events:auto!important}';
    document.head.append(check);
    try {
      for (let i = 0; i <= 8; i++) for (let j = 0; j <= 8; j++) {
        const dx = Math.min(8, r.width / 4), dy = Math.min(8, r.height / 4);
        const hit = document.elementFromPoint(r.left + dx + i * (r.width-2*dx)/8,
                                              r.top + dy + j * (r.height-2*dy)/8);
        if (!el.contains(hit)) fail('clipped or covered by ' + hit?.tagName);
      }
    } finally {
      check.remove();
    }
    const light = root.querySelector('#light');
    light.style.cssText = `left:${r.x}px;top:${r.y}px;width:${r.width}px;height:${r.height}px`;
    light.hidden = false;
    root.querySelector('#ring').hidden = !click;
    return { bounds: r.toJSON(), cursor: [pointer.offsetLeft, pointer.offsetTop] };
  }, { label, position, click });
}

async function motion(cdp, page, kind, from, to) {
  if (kind === 'glide') await page.evaluate(([x, y]) => {
    const root = document.querySelector('#cas-walkthrough').shadowRoot;
    root.querySelector('#light').hidden = true;
    const pointer = root.querySelector('#pointer');
    pointer.style.left = x + 'px';
    pointer.style.top = y + 'px';
  }, from);
  const frames = [];
  const receive = ({ data, metadata, sessionId }) => {
    frames.push({ image: Buffer.from(data, 'base64'), time: metadata.timestamp });
    cdp.send('Page.screencastFrameAck', { sessionId });
  };
  cdp.on('Page.screencastFrame', receive);
  await cdp.send('Page.startScreencast', { format: 'jpeg', quality: 92 });
  await page.evaluate(async ({ kind, to }) => {
    const root = document.querySelector('#cas-walkthrough').shadowRoot;
    const node = root.querySelector(kind === 'glide' ? '#pointer' : '#ring');
    const left = node.offsetLeft, top = node.offsetTop;
    if (kind === 'glide') {
      node.style.left = to[0] + 'px';
      node.style.top = to[1] + 'px';
    }
    const keys = kind === 'glide'
      ? [{ transform: `translate(${left-to[0]}px,${top-to[1]}px)` }, { transform: 'none' }]
      : [{ opacity: 1, transform: 'scale(.7)' }, { opacity: 0, transform: 'scale(1.6)' }];
    await node.animate(keys, { duration: 400, easing: 'ease-in-out', fill: 'forwards' }).finished;
  }, { kind, to });
  await cdp.send('Page.stopScreencast');
  cdp.off('Page.screencastFrame', receive);
  if (frames.length < 2) throw Error('No compositor motion for ' + kind);
  return frames;
}

async function record(page, cdp, b, theme, save) {
  const target = page.locator(b.target_selector);
  const click = b.action === 'click';
  const result = click && page.locator(b.result_selector);
  await target.waitFor({ state: 'visible' });
  if (click && await result.isVisible()) throw Error(b.id + ': promised result already visible');
  if (b.action === 'scroll') {
    await target.evaluate(el => el.scrollIntoView({ block: 'center', behavior: 'instant' }));
  }
  await overlay(page, b, theme);
  const cue = await frame(target, b.id, true, false);
  const packets = [];
  if (save) {
    const glide = await motion(cdp, page, 'glide', b.cursor, cue.cursor);
    const end = glide.at(-1).time;
    for (const f of glide) packets.push({ image: f.image, time: f.time - end - 1/60 });
  }
  const check = await frame(target, b.id, true, click);
  if (JSON.stringify(check) !== JSON.stringify(cue)) throw Error(b.id + ': target moved during cue');
  if (save) packets.push({ time: 0, image: await page.screenshot(jpeg) });
  let after;
  if (click) {
    await target.click();
    await result.waitFor({ state: 'visible' }).catch(error => {
      throw Error(`${b.id}: missing click result ${b.result_selector}. ${error.message}`);
    });
    await overlay(page, { ...b, cursor: cue.cursor }, theme);
    await result.evaluate(el => el.scrollIntoView({ block: 'center', behavior: 'instant' }));
    after = await frame(result, b.id + ' result', false, true);
    if (save) {
      // Remove load latency. The first verified result lands three frames after the click.
      const ripple = await motion(cdp, page, 'ripple');
      for (const f of ripple) packets.push({ image: f.image, time: .1 + (f.time - ripple[0].time) });
      after = await frame(result, b.id + ' result', false, false);
      packets.push({ image: await page.screenshot(jpeg), time: packets.at(-1).time + 1/60 });
    }
  }
  return { cue, after, packets };
}

async function chapter(browser, theme, beats, signature, cursor) {
  const first = beats[0];
  const url = new URL(first.url);
  const source = url.protocol === 'file:' ? fs.readFileSync(fileURLToPath(url)) : first.revision;
  const digest = createHash('sha256').update(signature).update(source)
    .update(JSON.stringify([url.href, first.chapter_pill, first.revision, cursor]));
  // A beat depends on every prior action in its chapter. A fresh context at
  // each chapter boundary makes other chapters independent of those actions.
  let dirty = false;
  for (const b of beats) {
    digest.update(JSON.stringify([b.id, b.action, b.target_selector, b.result_selector]));
    b.key = digest.copy().digest('hex');
    b.index = path.join(plan.cache, b.id + '.json');
    const old = fs.existsSync(b.index) && JSON.parse(fs.readFileSync(b.index));
    dirty ||= plan.recapture === b.id || old.key !== b.key || !old.files.every(f => fs.existsSync(f.path));
    if (dirty) fs.rmSync(b.index, { force: true });
    else b.scene = { ...old, reused: true };
  }
  if (!dirty) return beats.at(-1).scene.cue.cursor;
  const page = await browser.newPage(options);
  page.setDefaultTimeout(8000);
  const cdp = await page.context().newCDPSession(page);
  await cdp.send('Emulation.setScrollbarsHidden', { hidden: true });
  await page.route('**/*', route => {
    const u = new URL(route.request().url());
    const allowed = url.protocol === 'file:' ? u.protocol === 'file:' : local(u.href);
    return allowed ? route.continue() : route.abort();
  });
  let problem;
  page.on('response', response => { if (response.status() >= 500) problem = 'HTTP ' + response.status(); });
  page.on('pageerror', error => { problem = error.message; });
  const response = await page.goto(first.url);
  if (response && !response.ok()) throw Error(first.id + ': HTTP ' + response.status());
  for (const b of beats) {
    const { cue, after, packets } = await record(page, cdp, { ...b, cursor }, theme, !b.scene);
    if (problem) throw Error(b.id + ': ' + problem);
    cursor = cue.cursor;
    if (b.scene) {
      if (JSON.stringify([cue, after]) !== JSON.stringify([b.scene.cue, b.scene.after]))
        throw Error(b.id + ': prerequisite changed, recapture from this beat');
      continue;
    }
    const files = packets.map(({image, time}, i) => {
      const name = path.join(plan.cache, `${b.id}-${i}.jpg`);
      fs.writeFileSync(name, image);
      return { path: name, time };
    });
    b.scene = { key: b.key, cue, after, files, reused: false };
    fs.writeFileSync(b.index, JSON.stringify(b.scene));
  }
  await page.close();
  return cursor;
}

async function main() {
  const browser = await chromium.launch({ headless: true, args: ['--disable-gpu', '--force-device-scale-factor=1.5'] });
  try {
    const theme = await cards(browser);
    const key = createHash('sha256').update(fs.readFileSync(__filename)).update(css).digest();
    let cursor = [1120, 660];
    for (const part of new Set(plan.beats.map(b => b.chapter))) {
      cursor = await chapter(browser, theme, plan.beats.filter(b => b.chapter === part), key, cursor);
    }
    fs.writeFileSync('scenes.json', JSON.stringify(plan.beats.map(b => b.scene)));
  } finally {
    await browser.close();
  }
}

main().catch(error => { console.error(error.message); process.exitCode = 1; });

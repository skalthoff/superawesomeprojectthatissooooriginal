// Time the player: start, seek, quality switch, audio switch; on one server.
const { chromium } = require('playwright');
const [base, movieId, hevcId] = process.argv.slice(2);
const sleep = ms => new Promise(r => setTimeout(r, ms));
(async () => {
  const b = await chromium.launch(); const p = await (await b.newContext({ viewport: { width: 1400, height: 900 } })).newPage();
  const errs = []; p.on('pageerror', e => errs.push(e.message)); p.on('console', m => { if (m.type() === 'error' && !/Failed to load|TUNNEL/.test(m.text())) errs.push(m.text().slice(0, 150)); });
  const reqs = []; p.on('response', r => { const u = r.url(); if (u.startsWith(base) && !u.includes('/web/') && /PlaybackInfo|master|main\.m3u8|stream|hls/i.test(u)) reqs.push(r.status() + ' ' + u.replace(base, '').replace(/api_key=[^&]+|ApiKey=[^&]+/i, '').slice(0, 140)); });
  await p.goto(base + '/web/'); await sleep(3000);
  if (await p.locator('.btnManual').isVisible().catch(() => false)) await p.click('.btnManual');
  await p.fill('#txtManualName', 'admin'); await p.fill('#txtManualPassword', 'pw'); await p.locator('.manualLoginForm button[type=submit]').click(); await p.waitForURL(/home/); await sleep(2000);
  const st = () => p.evaluate(() => { const v = document.querySelector('video'); return v ? { t: +v.currentTime.toFixed(2), rs: v.readyState, paused: v.paused, w: v.videoWidth } : null; });
  // wait until playing at/after position `min`, return ms
  const until = async (min, max = 30000) => { const t0 = Date.now(); while (Date.now() - t0 < max) { const s = await st(); if (s && s.rs >= 3 && !s.paused && s.t >= min) return Date.now() - t0; await sleep(100); } return -1; };
  const osd = async () => { for (const [x, y] of [[600, 400], [650, 420], [700, 440]]) { await p.mouse.move(x, y); await sleep(150); } };
  const menu = async (btn, ...items) => { await osd(); await p.locator(btn).locator('visible=true').first().click({ timeout: 5000 }); await sleep(600); for (const i of items) { await p.locator('.actionSheetMenuItem').filter({ hasText: i }).locator('visible=true').first().click({ timeout: 5000 }); await sleep(600); } };
  const out = {};
  const run = async (name, fn) => { const n0 = reqs.length; try { out[name] = await fn(); } catch (e) { out[name] = 'FAIL ' + e.message.split('\n')[0]; } out[name + ' reqs'] = reqs.slice(n0).slice(0, 6); };
  for (const [label, id] of [['h264', movieId], ['hevc', hevcId]]) {
    await p.goto(base + '/web/#/details?id=' + id); await sleep(2500);
    const t0 = Date.now(); await p.locator('.mainDetailButtons .btnPlay').locator('visible=true').first().click();
    await run(label + ' start ms', async () => { const ms = await until(0.1); return ms < 0 ? -1 : Date.now() - t0; });
    await sleep(2000);
    await run(label + ' seek->60 ms', async () => { await p.evaluate(() => { document.querySelector('video').currentTime = 60; }); return until(60.1); });
    await sleep(1500);
    await run(label + ' quality 1.5Mbps ms', async () => { const t = Date.now(); await menu('.btnVideoOsdSettings', 'Quality', '1.5 Mbps'); const ms = await until(0, 30000); const s = await st(); return { ms: ms < 0 ? -1 : Date.now() - t, at: s }; });
    await sleep(2000);
    await run(label + ' seek in transcode ->20 ms', async () => { await p.evaluate(() => { document.querySelector('video').currentTime = 20; }); return until(20.1); });
    if (label === 'h264') {
      await sleep(1500);
      await run('h264 audio->French ms', async () => { const t = Date.now(); await menu('.btnAudio', 'French'); const ms = await until(0); const s = await st(); return { ms: ms < 0 ? -1 : Date.now() - t, at: s }; });
      await run('playback info', async () => { await menu('.btnVideoOsdSettings', 'Playback Info'); await sleep(1500); return (await p.locator('.playerStats').innerText().catch(() => '')).replace(/\n/g, ' | ').slice(0, 400); });
    }
    await p.goBack(); await sleep(3000);
  }
  out.errors = errs.slice(0, 10);
  console.log(JSON.stringify(out, null, 1)); await b.close();
})();

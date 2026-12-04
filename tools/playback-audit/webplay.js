const { chromium } = require('playwright');
const [base, id] = process.argv.slice(2);
const sleep = ms => new Promise(r => setTimeout(r, ms));
(async () => {
  const browser = await chromium.launch();
  const page = await (await browser.newContext()).newPage();
  page.on('response', r => { const u = r.url(); if (u.startsWith(base) && !u.includes('/web/') && /Audio|PlaybackInfo|Playing|universal|master|Videos/i.test(u)) console.log(r.request().method(), r.status(), u.replace(base,'').replace(/api_key=[^&]+|ApiKey=[^&]+/,'K').slice(0,260)); });
  await page.goto(base + '/web/'); await sleep(4000);
  if (await page.locator('.btnManual').isVisible().catch(() => false)) await page.locator('.btnManual').click();
  await page.fill('#txtManualName', 'admin'); await page.fill('#txtManualPassword', 'pw');
  await page.locator('.manualLoginForm button[type=submit]').click();
  await page.waitForURL(/home/, { timeout: 15000 }); await sleep(2000);
  await page.goto(base + '/web/#/details?id=' + id); await sleep(3000);
  await page.locator('.mainDetailButtons .btnPlay, .btnPlay').locator('visible=true').first().click();
  await sleep(8000);
  console.log('PLAYER', JSON.stringify(await page.evaluate(() => { const v = document.querySelector('audio,video'); return v && { t: v.currentTime, err: v.error && v.error.code, src: v.currentSrc.slice(-120) }; })));
  await browser.close();
})();

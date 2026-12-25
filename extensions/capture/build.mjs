import { build } from 'esbuild';
import { copyFile, mkdir, readFile, writeFile } from 'node:fs/promises';

const keys = JSON.parse(await readFile('public-keys.json', 'utf8'));
for (const profile of ['dev', 'daily']) {
  const outdir = 'build/' + profile;
  const manifest = {
    manifest_version: 3,
    name: '散修 · 网页剪藏' + (profile === 'dev' ? '（开发版）' : ''),
    version: '1.0.0',
    minimum_chrome_version: '116',
    key: keys[profile],
    description: '手动保存文章、选段和链接到本机资料收件箱。',
    permissions: ['activeTab', 'scripting', 'nativeMessaging', 'contextMenus', 'storage'],
    background: { service_worker: 'worker.js' },
    action: { default_title: '保存到散修', default_popup: 'popup.html' },
    options_ui: { page: 'recent.html', open_in_tab: true },
    commands: {
      _execute_action: {
        suggested_key: { default: 'Alt+Shift+S', mac: 'MacCtrl+Shift+S' },
        description: '保存到散修',
      },
    },
  };
  await mkdir(outdir, { recursive: true });
  await build({
    entryPoints: ['src/worker.js', 'src/popup.js', 'src/inject.js'],
    bundle: true,
    target: 'chrome116',
    outdir,
    format: 'iife',
    define: { SANXIU_PROFILE: JSON.stringify(profile) },
    legalComments: 'inline',
  });
  await writeFile(outdir + '/manifest.json', JSON.stringify(manifest, null, 2));
  const template = (await readFile('src/popup.html', 'utf8')).replace(
    '<link rel="stylesheet" href="popup.css" />',
    '<style>' + (await readFile('src/popup.css', 'utf8')) + '</style>',
  );
  await writeFile(outdir + '/popup.html', template.replace('<body>', '<body class="popup">'));
  await writeFile(outdir + '/recent.html', template);
  await copyFile('src/popup.css', outdir + '/popup.css');
  await copyFile('node_modules/@mozilla/readability/LICENSE.md', outdir + '/LICENSE.Readability.txt');
  await copyFile('LICENSE.Apache-2.0.txt', outdir + '/LICENSE.Apache-2.0.txt');
}

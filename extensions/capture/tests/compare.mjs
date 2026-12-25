import { build } from 'esbuild';
import assert from 'node:assert/strict';
import { isDeepStrictEqual } from 'node:util';
import { articles, exceptions } from '../../../tests/fixtures/capture/browser/articles.mjs';

export async function compare(page) {
  const {
    outputFiles: [bundle],
  } = await build({
    bundle: true,
    write: false,
    format: 'iife',
    stdin: {
      resolveDir: process.cwd(),
      contents: `
      import {extract} from './src/extract.js';
      import {Readability} from '@mozilla/readability';
      import Defuddle from 'defuddle';
      globalThis.compare = () => {
        const context = document;
        const candidates = {
          readability: doc => new Readability(doc,{serializer:el=>el,charThreshold:80}).parse()?.content,
          defuddle: doc => {
            const article = new Defuddle(doc,{url:context.location.href,useAsync:false}).parse();
            const template = doc.createElement('template');
            template.innerHTML = article.content;
            const div = doc.createElement('div');
            div.append(template.content);
            return div;
          }
        };
        const results = {};
        for (const [name,parse] of Object.entries(candidates)) {
          const start = performance.now();
          try { results[name] = {blocks:extract(context,'article',parse)?.blocks || [],ms:performance.now()-start}; }
          catch(e) { results[name]={blocks:[],error:e.message,ms:performance.now()-start}; }
        }
        return {...results,actual:extract(context,'article')};
      };
    `,
    },
  });
  const report = {
    readability: { missed: [], ms: 0 },
    defuddle: { missed: [], ms: 0 },
    actual: { missed: [] },
  };
  for (const fixture of articles) {
    await page.goto(fixture.url);
    await page.addScriptTag({ content: bundle.text });
    const result = await page.evaluate(() => globalThis.compare());
    const { input, images } = result.actual;
    for (const name of ['readability', 'defuddle']) {
      if (!isDeepStrictEqual(result[name].blocks, fixture.expected)) report[name].missed.push(fixture.id);
      report[name].ms += result[name].ms;
    }
    try {
      assert.equal(input.scope, 'full');
      assert.equal(input.title, fixture.title);
      assert.equal(input.author, fixture.author);
      assert.deepEqual(input.blocks, fixture.expected);
      assert.equal(images.length, fixture.expected.filter((b) => b.kind === 'image').length);
      assert(input.blocks[fixture.anchor.block].text.includes(fixture.anchor.text));
    } catch (e) {
      report.actual.missed.push(fixture.id);
      console.log(fixture.id, e.message);
    }
  }
  console.log('Extraction only · authored HTML · exact block comparison with fixed truth', report);
  assert.deepEqual(report.actual.missed, []);
  for (const id of Object.keys(exceptions)) {
    await page.goto('https://learning.example.org/' + id);
    await page.addScriptTag({ content: bundle.text });
    const { input, images } = await page.evaluate(() => globalThis.compare().actual);
    assert.doesNotMatch(JSON.stringify(input), /排除|writer-local:|NONPUBLIC|unsubscribe/i);
    if (id === 'E01') assert.equal(input.scope, 'preview');
    if (id === 'E04') {
      assert.equal(input.blocks.filter((b) => b.kind === 'image').length, 3);
      assert.equal(images.length, 2);
      assert.equal(images[0].source, images[1].source);
    }
    if (id === 'E07') assert(input.blocks.some((b) => b.text === '允许保存。'));
    if (id === 'E08') {
      assert.equal(images.length, 0);
      assert.equal(input.scope, 'partial');
      assert(input.gaps.length);
    }
    if (id === 'E09') assert.equal(images.length, 0);
  }
}

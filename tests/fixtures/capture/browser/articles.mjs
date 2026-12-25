// All prose, fixtures and the 10 × 10 PNG are authored for this repository.
// B = ordinary article. S = permitted stand-alone publisher material on a
// synthetic origin. None represents a live Substack page or account.
export const png = 'iVBORw0KGgoAAAANSUhEUgAAAAoAAAAKCAIAAAACUFjqAAAAM0lEQVR4nGN40WqBBzF4NZQTkMajAiqNSwVCGqsKFGlMFejSaCqwSCOrwC4NV4FTGqICAJh5kuHm8UnhAAAAAElFTkSuQmCC';
const img = 'data:image/png;base64,'+png;
const photo = alt => '<img alt="'+alt+'" src="'+img+'">';
const first = '问题从一枚硬币开始。把正反两面各记一次，能说明明天也会这样吗？';
const last = '回到最初的问题，下一次的结果仍然未知。';
const cases = [
  ['B01','样本与明天','<nav>排除导航</nav><p>为什么在小样本下会失效？</p><aside>排除推荐</aside>',
    [['paragraph','为什么在小样本下会失效？']]],
  ['B02','空行也有含义','<pre><code>def fraction(n):\n\treturn n / 10\n\nprint(fraction(4))</code></pre>',
    [['code','def fraction(n):\n\treturn n / 10\n\nprint(fraction(4))']]],
  ['B03','高亮代码','<pre><code><span>fn</span> toss() {\n    <b>roll</b>();\n}</code></pre>',
    [['code','fn toss() {\n    roll();\n}']]],
  ['B04','宽表与图注','<table style="width:2400px"><caption>分组投掷</caption><tr><th>甲组</th><th>乙组</th></tr><tr><td>17</td><td>19</td></tr></table><figure>'+photo('甲乙分组')+'<figcaption>青色标出甲组。</figcaption></figure>',
    [['paragraph','分组投掷'],['table','甲组\t乙组\n17\t19'],['image','甲乙分组'],['paragraph','青色标出甲组。']]],
  ['B05','公式来源','<div class="katex"><math><annotation encoding="application/x-tex">p = k/n</annotation></math></div>',
    [['formula','p = k/n']]],
  ['B06','只保留实际图片','<picture><img alt="响应图" srcset="'+img+' 1x" src="'+img+'"></picture><img alt="后图" loading="lazy" src="'+img+'">',
    [['image','响应图'],['image','后图']]],
  ['B07','重复句与定位','<p>重复一次。</p><h2 id="bis">第二组</h2><p>重复一次。</p><p><a href="#bis">返回第二组</a></p>',
    [['paragraph','重复一次。'],['heading','第二组',2],['paragraph','重复一次。'],['paragraph','返回第二组','#bis']]],
  ['B08','左右分栏','<section style="columns:2"><p>先看左栏。</p><p>再看右栏。</p></section><section><h3>附录</h3><p>样本编号为丙。</p></section>',
    [['paragraph','先看左栏。'],['paragraph','再看右栏。'],['heading','附录',3],['paragraph','样本编号为丙。']]],
  ['B09','顺序与反例','<ol><li>限定总体<ul><li>记录异常</li></ul></li><li>检查偏差</li></ol><blockquote><p>不要把一次结果当作趋势。</p></blockquote>',
    [['list','限定总体'],['list','记录异常'],['list','检查偏差'],['quote','不要把一次结果当作趋势。']]],
  ['B10','复盘计算与误差','<h2>重采样</h2><pre>for k in draws:\n    save(k)</pre><math alttext="E[X] = np"></math><blockquote>不要提前停止实验。</blockquote>',
    [['heading','重采样',2],['code','for k in draws:\n    save(k)'],['formula','E[X] = np'],['quote','不要提前停止实验。']]],
  ['S01','What repeats?','<h2>One trial</h2><p>The first outcome is a record of one attempt. It cannot describe the spread of an entire experiment.</p><h2>Another trial</h2><p>Keep the denominator and the stopping rule alongside your observations.</p>',
    [['heading','One trial',2],['paragraph','The first outcome is a record of one attempt. It cannot describe the spread of an entire experiment.'],['heading','Another trial',2],['paragraph','Keep the denominator and the stopping rule alongside your observations.']]],
  ['S02','观察者来信','<p>今天的记录写在纸片背面。细节越多，越容易发现遗漏。</p>',
    [['paragraph','今天的记录写在纸片背面。细节越多，越容易发现遗漏。']]],
  ['S03','标题层级','<h2>假设</h2><h3>前提</h3><h4>样本量</h4>',
    [['heading','假设',2],['heading','前提',3],['heading','样本量',4]]],
  ['S04','脚注与返回','<p id="r">这句话有一个条件。</p><ol><li id="fn1">条件是独立。<a href="#r">↩</a></li></ol>',
    [['paragraph','这句话有一个条件。'],['footnote','条件是独立。↩','#r']]],
  ['S05','保留可用链接','<pre>n = 10\nfor i in range(n):\n    toss()</pre><p><a href="/method">实验方法</a></p>',
    [['code','n = 10\nfor i in range(n):\n    toss()'],['paragraph','实验方法','/method']]],
  ['S06','两种图表','<figure>'+photo('前三轮')+'<figcaption>前三轮。</figcaption></figure><figure>'+photo('后三轮')+'<figcaption>后三轮。</figcaption></figure>',
    [['image','前三轮'],['paragraph','前三轮。'],['image','后三轮'],['paragraph','后三轮。']]],
  ['S07','独立出版材料','<p>作者授权提供的单独原稿。</p>',
    [['paragraph','作者授权提供的单独原稿。']]],
  ['S08','信件正文','<p>仅保留信件内容。</p><a href="/unsubscribe/private">排除退订</a><img src="'+img+'" width="1" height="1">',
    [['paragraph','仅保留信件内容。']]],
  ['S09','新增限定条件','<h2>第二版</h2><p>这一结论只适用于独立样本。</p><p>重复测量同一枚硬币仍可能相关。</p>',
    [['heading','第二版',2],['paragraph','这一结论只适用于独立样本。'],['paragraph','重复测量同一枚硬币仍可能相关。']]],
  ['S10','图表与脚注','<figure>'+photo('折线图')+'<figcaption>图一。</figcaption></figure><table><tr><td>十次</td><td>四次</td></tr></table><p class="footnote">附注，按天汇总。</p>',
    [['image','折线图'],['paragraph','图一。'],['table','十次\t四次'],['footnote','附注，按天汇总。']]]
];

export const articles = cases.map(([id,title,body,middle]) => {
  const url = 'https://learning.example.org/materials/'+id;
  const author = id.startsWith('B') ? '江禾' : '穆弦';
  const html = '<!doctype html><meta charset="utf-8"><title>'+title+'</title><meta name="author" content="'+author+'">'+
    '<nav>排除顶栏</nav><article><h1>'+title+'</h1><p>'+first+'</p>'+body+'<p>'+last+'</p></article><footer>排除底栏</footer>';
  const expected = [['heading',title,1],['paragraph',first],...middle,['paragraph',last]].map(([kind,text,extra])=>({
    kind,text,...(typeof extra==='number'?{level:extra}:extra?{url:new URL(extra,url).href}:{})
  }));
  return {id,author,title,url,html,expected,anchor:{block:1,text:'一枚硬币'},holdout:Number(id.slice(1))>=9};
});

export const exceptions = {
  E01:'<article><p>这是仅供预览的开头。</p><div data-paywall>查看余下内容</div></article>',
  E04:'<article><p>按三处使用，两处重复，一处丢失。</p>'+photo('首图')+photo('重复图')+'<img alt="异域图" src="https://media.example.net/chart.png"></article>',
  E07:'<article><p>允许保存。</p><input value="排除表单"><div style="display:none">排除隐藏</div><form><p>排除输入</p></form><div contenteditable="true">排除编辑</div><a href="writer-local://notes/secret">非活动链接</a><script type="text/plain">排除脚本</script></article>',
  E08:'<article><p>保留正文。</p><img src="data:image/gif;base64,AA==" alt="坏图"><canvas aria-label="交互图"></canvas></article>',
  E09:'<article><p>信件正文。</p><a href="/unsubscribe/email">排除退订</a><img alt="排除跟踪" width="1" height="1" src="'+img+'"><a href="/?access_token=NONPUBLIC">链接已去除</a></article>',
};

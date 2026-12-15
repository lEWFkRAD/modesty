#!/usr/bin/env python3
"""Live dashboard for the modesty stress battery v2. Serves on 127.0.0.1:8791.
Reads the JSONL/log files the battery writes in ~/work/modesty-stress-20261215/ and
renders phase progress, anomalies, recent API-sweep probes, sysmon chart and perf results.
Auto-refreshes every 2s from the browser side."""
import json, os
from http.server import HTTPServer, SimpleHTTPRequestHandler

OUT = os.path.expanduser("~/work/modesty-stress-20261215")

def tail(path, n):
    try:
        with open(path, "r", errors="replace") as f:
            lines = f.readlines()
        return lines[-n:]
    except Exception:
        return []

def data():
    d = {}
    d["progress"] = [l.rstrip("\n") for l in tail(os.path.join(OUT, "progress.log"), 45)]
    d["anomalies"] = [l.rstrip("\n") for l in tail(os.path.join(OUT, "bugs.md"), 25)]
    sweep = []
    for l in tail(os.path.join(OUT, "api_sweep.jsonl"), 60):
        try:
            sweep.append(json.loads(l))
        except Exception:
            pass
    d["sweep"] = sweep[-36:]
    sysmon = []
    for l in tail(os.path.join(OUT, "sysmon.jsonl"), 150):
        try:
            sysmon.append(json.loads(l))
        except Exception:
            pass
    d["sysmon"] = sysmon[-100:]
    perf = []
    for l in tail(os.path.join(OUT, "perf_chat.jsonl"), 40):
        try:
            perf.append(json.loads(l))
        except Exception:
            pass
    d["perf"] = perf[-24:]
    try:
        with open(os.path.join(OUT, "summary.json")) as f:
            d["summary"] = json.load(f)
    except Exception:
        d["summary"] = None
    counts = {}
    for fn in ("api_sweep.jsonl", "sysmon.jsonl", "perf_chat.jsonl", "fuzz.jsonl", "cli.jsonl", "conc_sweep.jsonl"):
        try:
            counts[fn] = sum(1 for _ in open(os.path.join(OUT, fn)))
        except Exception:
            counts[fn] = 0
    d["counts"] = counts
    try:
        with open(os.path.join(OUT, "build_identity.jsonl")) as f:
            first = f.readline()
        d["build"] = json.loads(first).get("build_git_sha", "?")
    except Exception:
        d["build"] = "?"
    return d

HTML = """<!doctype html>
<html><head><meta charset="utf-8"><title>Modesty battery v2 — live</title>
<style>
:root{--bg:#131316;--panel:#1b1b1f;--line:#2a2a30;--fg:#e9e6dd;--mut:#8b8894;--acc:#7fb3ff;--ok:#5ad07f;--warn:#e8b34b;--err:#ff6b6b}
*{box-sizing:border-box;margin:0;padding:0}
body{background:var(--bg);color:var(--fg);font:13px/1.45 ui-monospace,'Cascadia Mono',monospace;height:100vh;display:flex;flex-direction:column;overflow:hidden}
header{display:flex;align-items:center;gap:14px;padding:10px 16px;border-bottom:1px solid var(--line);background:var(--panel)}
header h1{font-size:15px;letter-spacing:.06em}
.dot{width:10px;height:10px;border-radius:50%;background:var(--ok);box-shadow:0 0 8px var(--ok);animation:pulse 2s infinite}
@keyframes pulse{50%{opacity:.4}}
#meta{color:var(--mut);font-size:12px}
#counts{margin-left:auto;display:flex;gap:14px;color:var(--mut);font-size:12px}
#counts b{color:var(--acc)}
main{flex:1;display:grid;grid-template-columns:1.1fr 1.2fr 1fr;gap:10px;padding:10px;min-height:0}
.panel{background:var(--panel);border:1px solid var(--line);border-radius:8px;display:flex;flex-direction:column;min-height:0;overflow:hidden}
.panel h2{font-size:11px;letter-spacing:.12em;color:var(--mut);padding:8px 12px;border-bottom:1px solid var(--line);text-transform:uppercase}
.feed{flex:1;overflow-y:auto;padding:8px 12px;font-size:12px}
.feed div{padding:1px 0;white-space:pre-wrap;word-break:break-word}
.feed .anom{color:var(--err)}
.feed .phase{color:var(--acc)}
table{width:100%;border-collapse:collapse;font-size:12px}
th{color:var(--mut);text-align:left;padding:4px 10px;border-bottom:1px solid var(--line);font-weight:normal}
td{padding:3px 10px;border-bottom:1px solid #222226}
.s200{color:var(--ok)}.s4xx{color:var(--warn)}.s5xx{color:var(--err)}.s0{color:var(--mut)}
#chartwrap{padding:8px 12px;height:170px}
canvas{width:100%;height:100%}
.legend{display:flex;gap:14px;padding:0 12px 8px;color:var(--mut);font-size:11px}
.legend i{display:inline-block;width:10px;height:3px;margin-right:5px;vertical-align:middle}
#perf{flex:1;overflow-y:auto;padding:6px 12px;font-size:12px}
#perf div{padding:2px 0;border-bottom:1px solid #222226}
#done{display:none;padding:10px 16px;background:#12351d;color:var(--ok);border-top:1px solid var(--line);font-size:13px}
</style></head><body>
<header>
  <span class="dot"></span>
  <h1>MODESTY STRESS BATTERY v2 — LIVE</h1>
  <span id="meta">connecting…</span>
  <span id="counts"></span>
</header>
<div id="done">BATTERY COMPLETE — summary.json written. Scroll the feed for the full anomaly list.</div>
<main>
  <section class="panel">
    <h2>Battery feed — progress.log</h2>
    <div class="feed" id="feed"></div>
  </section>
  <section class="panel">
    <h2>API sweep — recent probes</h2>
    <div style="flex:1;overflow-y:auto"><table><thead><tr><th>route</th><th>st</th><th>ms</th></tr></thead><tbody id="sweep"></tbody></table></div>
    <h2>Perf chat — recent turns</h2>
    <div id="perf" style="height:34%"></div>
  </section>
  <section class="panel">
    <h2>System monitor — last 100 samples (5s)</h2>
    <div id="chartwrap"><canvas id="chart"></canvas></div>
    <div class="legend">
      <span><i style="background:#7fb3ff"></i>modesty RSS MiB</span>
      <span><i style="background:#5ad07f"></i>mem available MiB</span>
      <span><i style="background:#e8b34b"></i>load1 ×10</span>
    </div>
    <h2>Anomalies — bugs.md</h2>
    <div class="feed" id="anom" style="height:30%"></div>
  </section>
</main>
<script>
let done=false;
function esc(s){return String(s).replace(/[&<>]/g,c=>({'&':'&amp;','<':'&lt;','>':'&gt;'}[c]))}
function stClass(s){if(s===0)return's0';if(s>=500)return's5xx';if(s>=400)return's4xx';return's200'}
function render(d){
  document.getElementById('meta').textContent='build '+(d.build||'?')+' · feed '+d.progress.length+' lines';
  const c=d.counts||{};
  document.getElementById('counts').innerHTML=Object.entries(c).map(([k,v])=>'<span>'+k.replace('.jsonl','')+' <b>'+v+'</b></span>').join('');
  const feed=document.getElementById('feed');
  feed.innerHTML=d.progress.map(l=>{
    const cls=l.includes('ANOMALY')?'anom':(l.includes('PHASE')||l.includes('SOAK')||l.includes('===')?'phase':'');
    return '<div class="'+cls+'">'+esc(l)+'</div>';
  }).join('');
  feed.scrollTop=feed.scrollHeight;
  const anom=document.getElementById('anom');
  anom.innerHTML=d.anomalies.map(l=>'<div class="anom">'+esc(l)+'</div>').join('');
  anom.scrollTop=anom.scrollHeight;
  document.getElementById('sweep').innerHTML=d.sweep.map(r=>'<tr><td>'+esc(r.path)+'</td><td class="'+stClass(r.status)+'">'+r.status+'</td><td>'+(r.latency_ms!=null?r.latency_ms:'—')+'</td></tr>').join('');
  document.getElementById('perf').innerHTML=d.perf.map(p=>{
    const u=p.usage||{};
    return '<div><span class="'+stClass(p.status)+'">'+p.status+'</span> '+(p.variant||'')+' '+(p.latency_ms!=null?p.latency_ms+'ms':'')+(u.completion_tokens!=null?' · '+u.completion_tokens+' tok':'')+(p.error?' · '+esc(String(p.error).slice(0,60)):'')+'</div>';
  }).join('');
  if(d.summary){done=true;document.getElementById('done').style.display='block';}
  drawChart(d.sysmon||[]);
}
function drawChart(rows){
  const cv=document.getElementById('chart'),ctx=cv.getContext('2d');
  const W=cv.width=cv.clientWidth,H=cv.height=cv.clientHeight;
  ctx.clearRect(0,0,W,H);
  if(!rows.length)return;
  const series=[['modesty_rss_mib','#7fb3ff',1],['mem_available_mib','#5ad07f',1],['load1','#e8b34b',10]];
  let maxV=1;rows.forEach(r=>series.forEach(([k,,m])=>{const v=(r[k]||0)*m;if(v>maxV)maxV=v}));
  ctx.strokeStyle='#2a2a30';ctx.beginPath();ctx.moveTo(0,H-1);ctx.lineTo(W,H-1);ctx.stroke();
  series.forEach(([k,col,m])=>{
    ctx.strokeStyle=col;ctx.lineWidth=1.5;ctx.beginPath();
    rows.forEach((r,i)=>{const v=(r[k]||0)*m;const x=i/(rows.length-1||1)*W;const y=H-(v/maxV)*(H-6)-3;i===0?ctx.moveTo(x,y):ctx.lineTo(x,y)});
    ctx.stroke();
  });
}
async function tick(){
  try{const r=await fetch('/data');render(await r.json());}catch(e){document.getElementById('meta').textContent='dashboard server unreachable';}
}
tick();setInterval(tick,2000);
</script>
</body></html>"""

class H(SimpleHTTPRequestHandler):
    def do_GET(self):
        if self.path == "/data":
            body = json.dumps(data(), default=str).encode()
            self.send_response(200)
            self.send_header("Content-Type", "application/json")
            self.send_header("Cache-Control", "no-store")
            self.end_headers()
            self.wfile.write(body)
        else:
            self.send_response(200)
            self.send_header("Content-Type", "text/html; charset=utf-8")
            self.end_headers()
            self.wfile.write(HTML.encode())

    def log_message(self, *a):
        pass

if __name__ == "__main__":
    HTTPServer(("127.0.0.1", 8791), H).serve_forever()
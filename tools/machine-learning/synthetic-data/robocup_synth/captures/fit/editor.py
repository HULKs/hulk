"""Private, self-contained plan and section picker. No server."""

import json
from dataclasses import asdict
from pathlib import Path
from tempfile import TemporaryDirectory

import numpy as np

from ...fields import FIELDS
from ...recipe import load_yaml
from .paint import green_points
from .registration import (
    CHECKS,
    CONTROL,
    POSTS,
    Draft,
    cloud,
    register,
    transform,
)


def initial(data: np.ndarray) -> np.ndarray:
    """Find a provisional plan from green points even for a tilted capture."""
    turf = data[green_points(data), :3]
    if len(turf) < 24:
        message = "Not enough green points for a plan. Supply source picks."
        raise ValueError(message)
    sample = turf[:: max(1, len(turf) // 5000)]
    center = np.median(sample, axis=0)
    for _ in range(4):
        _, _, axes = np.linalg.svd(sample - center, full_matrices=False)
        distance = abs((sample - center) @ axes[2])
        sample = sample[distance <= np.quantile(distance, 0.8)]
        center = sample.mean(0)
    if np.quantile((data[:, :3] - center) @ axes[2], [0.02, 0.98]).sum() < 0:
        axes[2] *= -1
    axes[1] = np.cross(axes[2], axes[0])
    matrix = np.eye(4)
    matrix[:3, :3] = axes
    matrix[:3, 3] = -axes @ center
    return matrix


def edit(source: Path, path: Path, division: str) -> None:
    draft = (
        load_yaml(path)
        if path.exists()
        else {
            "field_id": "pitch",
            "field": asdict(FIELDS[division]),
            "baseline": None,
            "picks": {},
            "checks": {},
            "coverage": [],
            "heights": [0, 0],
            "omit": [],
            "gaps": {},
            "blockers": {},
            "rails": {},
            "ignore": [],
            "doubts": {},
            "lamps": [],
            "response": {"detail": "baked"},
            "appearances": {
                "day": {"volumes": [{"file": source.name}], "flux": 1}
            },
        }
    )
    if not isinstance(draft, dict):
        raise TypeError(path)
    data = cloud(source, 300_000)
    report = []
    try:
        pose, field = register(Draft.model_validate(draft), report)
    except ValueError as exc:
        if path.exists():
            report.append(str(exc))
        matrix = initial(data)
    else:
        matrix = pose.matrix()
        draft["field"] = asdict(field)
        report.append("Metric plan ready")
    data[:, :3] = transform(matrix, data[:, :3])
    page(path, draft, data, matrix, {}, report, source.name)


def page(
    path: Path,
    draft: dict,
    data: np.ndarray,
    matrix: np.ndarray,
    arrays: dict,
    report: list[str],
    source: str,
) -> None:
    for key in ("doubts", "blockers"):
        draft.setdefault(key, {})
    points = data[:: max(1, len(data) // 200_000)]
    lo, hi = np.percentile(points[:, :3], [1, 99], axis=0)
    lines = []
    for key, v in arrays.items():
        if key.startswith("line."):
            lines.extend(v.swapaxes(0, 1).tolist())
        elif key.startswith("vertices."):
            faces = arrays["faces." + key[9:]]
            lines.extend(v[faces[:, [0, 1, 2, 0]]].tolist())
    payload = json.dumps(
        {
            "draft": draft,
            "control": [*CONTROL, "above", *POSTS],
            "metric": bool(arrays) or "Metric plan ready" in report,
            "checks": CHECKS,
            "forward": matrix.tolist(),
            "inverse": np.linalg.inv(matrix).tolist(),
            "points": points.astype(float).round(5).tolist(),
            "lines": lines,
            "bounds": [lo.tolist(), hi.tolist()],
            "report": report,
            "filename": path.name,
            "source": source,
        },
        allow_nan=False,
    ).replace("<", r"\u003c")
    # Replace the directory entry without truncating a linked input file.
    with TemporaryDirectory(dir=path.parent) as temp:
        page_file = Path(temp) / "report.html"
        page_file.write_text(HTML.replace("__DATA__", payload))
        page_file.replace(path.with_suffix(".fit.html"))


HTML = r"""<!doctype html><meta charset=utf-8><title>Field survey</title>
<style>
body{margin:2vw;background:#142332;color:#eef6fa;font:15px/1.45 system-ui}
main{display:grid;grid-template-columns: minmax(0,2fr) minmax(320px,1fr);
gap:2vw}
canvas,textarea{width:100%;background:#081420;border-radius:6px;color:white}
canvas{cursor:crosshair}textarea{box-sizing:border-box;padding:10px}
button,input,select{margin:3px;padding:7px;border:0;border-radius:4px}
button{background:#88edcb;cursor:pointer}pre{white-space:pre-wrap;color:#ffd89f}
small{color:#b9d1e4}h2{font-size:17px;margin-bottom:4px}
</style>
<main><section><b>Plan</b> · +X right, +Y up · wheel to zoom around pointer
<button id="reset">Reset</button>
<label><input id="floor" type=checkbox checked>Floor slice</label>
<canvas id="plan" width="1280" height="840"></canvas>
<b>Side</b> · click to set height at the selected XY
<canvas id="side" width="1280" height="420"></canvas>
<small>Orange picks · blue independent checks · mint fit</small>
<pre id="log"></pre></section><aside>
<h2>1 · Set scale and orientations</h2>
Goal line centres (m) <input type=number min=0 step=.001 id="distance">
<p>Choose the positive goal on the right. Pick stripe centres in plan.
Signs give X then Y. For “above”, click over the positive goal then set
height on the side. Use the same two clicks for post tops.</p>
<h2>2 · Pick controls and independent checks</h2>
<select id="pick"></select><button id="next">Next</button>
<button id="undo">Undo</button>
<p id="progress"></p>
<h2>3 · Bound the camera and mark risks</h2>
<p>Save the controls, then rerun the editor to work in field metres.
Set camera heights below. Pick footprint vertices or click along each
doubled or damaged stripe in order. Use a fresh name per stretch.</p>
<select id="mode"><option>Pick</option><option>Coverage</option>
<option>Doubt</option><option>Blocker</option></select>
<input id="key" placeholder="name" size=10>
<input id="high" type=number step=.01 placeholder="height (m)" size=8>
<select id="volume"></select><p id="shown"></p>
<h2>4 · Confirm dimensions, marks, goals and light</h2>
<small>Use JSON to refine measurements. Leave the box to apply.</small>
<textarea id="settings" rows=16 spellcheck=false></textarea>
<button id="save">Save draft</button> <span id="status"></span>
</aside></main><script>
const {draft,control,checks,points,bounds,forward,inverse,lines,
       report,filename,metric,source}=__DATA__;
const get=id=>document.getElementById(id), select=get("pick"), mode=get("mode");
const views=[get("plan"),get("side")], undo=[], cameras=[];
function map(m,p){return m.slice(0,3).map(([a,b,c,d])=>a*p[0]+b*p[1]+c*p[2]+d)}
function volumes(){
  return Object.values(draft.appearances).flatMap(a=>a.volumes)}
function current(){
  return checks.includes(select.value)?draft.checks:draft.picks}
function reset(){
  const [a,b]=bounds;
  for(let i=0;i<2;i++){
    let j=i+1,c=views[i];
    cameras[i]=[(a[0]+b[0])/2,(a[j]+b[j])/2,
      .88*Math.min(c.width/(b[0]-a[0]),c.height/(b[j]-a[j]))];
  }
}
function draw(){
  let selected=current()[select.value], mark=selected&&map(forward,selected);
  views.forEach((canvas,i)=>{
    const ctx=canvas.getContext("2d"),[cx,cy,s]=cameras[i];
    const w=canvas.width,h=canvas.height;
    const x=p=>w/2+s*(p[0]-cx), y=p=>h/2-s*(p[i+1]-cy);
    const key=[cx,cy,s,i?mark?.[1]:get("floor").checked].join();
    if(canvas.key===key)ctx.putImageData(canvas.layer,0,0);else{
    ctx.clearRect(0,0,w,h);
    const band=(bounds[1][0]-bounds[0][0])*.012;
    for(const p of points){
      if(!i && get("floor").checked && Math.abs(p[2])>band)continue;
      if(i && mark && Math.abs(p[1]-mark[1])>band)continue;
      if(x(p)<0||x(p)>w||y(p)<0||y(p)>h)continue;
      ctx.fillStyle="rgb("+p.slice(3).map(v=>Math.round(v*270)).join(",")+")";
      ctx.fillRect(x(p)-1,y(p)-1,3,3)
    }
    canvas.layer=ctx.getImageData(0,0,w,h);canvas.key=key}
    ctx.strokeStyle="#79ffcb";ctx.lineWidth=1.5;
    for(const line of [...lines,...Object.values(draft.doubts),
        ...Object.values(draft.blockers).map(v=>v[0]),draft.coverage]){
      ctx.beginPath();for(const p of line)ctx.lineTo(x(p),y(p));ctx.stroke()
    }
    for(const [name,q] of Object.entries({...draft.picks,...draft.checks})){
      const p=map(forward,q), active=name===select.value;
      ctx.strokeStyle=checks.includes(name)?"#60ceff":"#ff973e";ctx.lineWidth=3;
      ctx.beginPath();ctx.arc(x(p),y(p),active?12:6,0,7);ctx.stroke();
      if(active){ctx.fillStyle="white";ctx.font="20px sans-serif";
        ctx.fillText(name,x(p)+14,y(p))}
    }
  });
  const pending=[...control,...checks].filter(
    k=>!(draft.picks[k]||draft.checks[k]));
  get("progress").textContent=pending.length+" left · "+
    (mark?mark.map(x=>x.toFixed(4)).join(" / "):"unpicked");
}
function sync(){
  get("settings").value=JSON.stringify(draft,null,2);
  get("distance").value=draft.baseline;
  const v=get("volume"),last=v.value;v.replaceChildren();
  volumes().forEach((row,i)=>v.add(new Option(row.file+" #"+(i+1),i)));
  if(last)v.value=last;
  v.onchange=()=>get("shown").textContent="Showing "+source+
    (volumes()[v.value]?.file===source?"":" · Reopen with this PLY to switch.");
  v.onchange()
  draw()
}
function change(action){
  undo.push(JSON.stringify(draft));action();sync()
}
function addRegion(p){
  const k=get("key").value,h=Number(get("high").value);
  if(mode.value==="Coverage"){draft.coverage.push(p.slice(0,2));return}
  if(!k || (mode.value!=="Doubt" && !(h>0))){
    alert("Name each stretch or solid. Include height for solids.");return
  }
  if(mode.value==="Blocker"){
    (draft.blockers[k]??=[[],h])[0].push(p.slice(0,2));return}
  (draft.doubts[k]??=[]).push([p[0],p[1],p[2]+.001]);
  const list=volumes()[get("volume").value].doubts??=[];
  if(!list.includes(k))list.push(k)
}
views.forEach((canvas,i)=>{
  function position(e){
    const [x,y,s]=cameras[i],b=canvas.getBoundingClientRect();
    return [x+canvas.width*(e.offsetX/b.width-.5)/s,
            y-canvas.height*(e.offsetY/b.height-.5)/s]
  }
  canvas.onwheel=e=>{
    e.preventDefault();const p=position(e),cam=cameras[i];
    cam[2]*=Math.exp(-e.deltaY*.002);const q=position(e);
    cam[0]+=p[0]-q[0];cam[1]+=p[1]-q[1];draw()
  };
  canvas.onclick=e=>{
    const [x,y]=position(e),name=select.value;
    if(i && (!current()[name]||mode.value!=="Pick"))return;
    let p=[x,y,0],best=Infinity;
    if(i){p=map(forward,current()[name]);p[2]=y}
    else for(const q of points){
      const dist=(q[0]-x)**2+(q[1]-y)**2+q[2]**2*.05;
      if(dist<best){best=dist;p[2]=q[2]}
    }
    change(()=>{
      if(mode.value==="Pick")current()[name]=map(inverse,p);
      else addRegion(p)
    })
  }
});
function restore(update){
  for(const k of Object.keys(draft))delete draft[k];
  Object.assign(draft,update)
}
get("settings").onchange=e=>{
  try{const update=JSON.parse(e.target.value);
    change(()=>restore(update))
  }catch(err){alert(err)}
};
get("distance").onchange=e=>change(()=>draft.baseline=Number(e.target.value));
get("reset").onclick=()=>{reset();draw()};get("floor").onchange=draw;select.onchange=draw;
get("next").onclick=()=>{
  select.selectedIndex=(select.selectedIndex+1)%select.length;draw()};
get("undo").onclick=()=>{if(undo.length){restore(JSON.parse(undo.pop()));sync()}};
get("save").onclick=()=>{
  const link=document.createElement("a");link.download=filename;
  link.href=URL.createObjectURL(new Blob([JSON.stringify(draft,null,2)]));
  link.click();
  get("status").textContent="Reopen with the downloaded file"
};
for(const name of [...control,...checks])
  select.add(new Option((checks.includes(name)?"Check · ":"")+name,name));
mode.disabled=!metric;
get("log").textContent=report.join("\n");reset();sync()
</script>"""

"use strict";
/* ---------- tool access model (INTENT D58; owner 2026-11-27 and 2026-11-29) ----------
   Shared by tools.html (tools.js), project.html (project settings, 도구 접근) and conversation.html (session 도구 접근).
   Access to each tool (integration, MCP server, server CLI) is set on three levels:
     project = a project (D.projects[i].id), agent = an agent kind (s.agent: "Claude Code", "Codex", "Gemini CLI"),
     session = one conversation (D.sessions[i].id).
   Each level is 허용 (allow), 요청 시 확인 (ask: every use waits for approval), 차단 (deny), or unset.
   A session's effective mode is the most restrictive of its project's, its agent's and its own setting: any 차단 wins, and
   확인 beats 허용. An unset level takes no part; when all three are unset the tool's default (def) applies.
   So a session-level 허용 never loosens a project or agent 차단 or 확인; the UI shows those options as disabled with the reason.
   Data: D.tools.access[toolKey] = {def, projects:{projectId:mode}, agents:{agentKind:mode}, sessions:{sessionId:mode}},
   toolKey "int:<id>", "mcp:<id>" or "cli:<id>". */
if(!D.tools) D.tools=JSON.parse(JSON.stringify(window.EMBER_DEMO.tools));
if(!D.integrations) D.integrations=JSON.parse(JSON.stringify(window.EMBER_DEMO.integrations));
/* saved state from before 2026-11-29 kept "agents" keyed by session id and CLI node lookups: take the new demo block */
(function(){var A=D.tools.access||{}, old=Object.keys(A).some(function(k){return !A[k].sessions})||D.tools.clis.some(function(c){return c.nodes})||!D.tools.clis.some(function(c){return c.kind==="skill"});
 if(old){D.tools=JSON.parse(JSON.stringify(window.EMBER_DEMO.tools)); save()}})();

var TL_ST={allow:["허용","green"],ask:["요청 시 확인","orange"],deny:["차단","red"]};
var TL_SHORT={allow:"허용",ask:"확인",deny:"차단"};
var TL_RANK={allow:0,ask:1,deny:2};
var TL_KIND={int:["연동","globe"],mcp:["MCP 서버","server-stack"],cli:["CLI & Skill","cmd"]};
var TL_LVL={project:"프로젝트",agent:"에이전트",session:"세션",def:"기본값"};
var TL_STATE={on:["사용 가능","green"],warn:["확인 필요","orange"],off:["꺼짐",""],busy:["연결 중","blue"]};
var INT_ST={on:["연결됨","green"],warn:["재인증 필요","orange"],off:["연결 안 됨",""],busy:["연결 중","blue"]};

function tlAcc(key){var A=D.tools.access, a=A[key]; if(!a) a=A[key]={def:"ask",projects:{},agents:{},sessions:{}};
 a.projects=a.projects||{}; a.agents=a.agents||{}; a.sessions=a.sessions||{}; return a}
/* explicit value on one level, "" when unset */
function tlLevel(key,lvl,id){var a=tlAcc(key); return (lvl==="project"?a.projects:lvl==="agent"?a.agents:a.sessions)[id]||""}
/* the stricter of two modes ("" = no constraint) */
function tlStrict(x,y){return !x?y:!y?x:(TL_RANK[x]>=TL_RANK[y]?x:y)}
/* reason text for a mode that came from a level */
function tlWhy(lvl,mode){var n=TL_LVL[lvl]; return lvl==="def"?"기본값 따름":mode==="deny"?n+" 차단":mode==="ask"?n+"에서 확인":n+" 허용"}
/* the cap from project and agent only (what a session setting cannot loosen): {mode, lvl} or null */
function tlCap(key,s){var p=tlLevel(key,"project",s.project), g=tlLevel(key,"agent",s.agent);
 if(!p&&!g) return null; var m=tlStrict(p,g); return {mode:m, lvl:p===m?"project":"agent"}}
/* effective mode of a session: {mode, lvl, why}; ties name the project first, then the agent, then the session */
function tlEff(key,s){var cap=tlCap(key,s), own=tlLevel(key,"session",s.id);
 if(!cap&&!own){var d=tlAcc(key).def; return {mode:d,lvl:"def",why:tlWhy("def",d)}}
 var m=tlStrict(cap&&cap.mode,own), lvl=cap&&cap.mode===m?cap.lvl:"session"; return {mode:m,lvl:lvl,why:tlWhy(lvl,m)}}
/* what one project's sessions get when nothing narrower is set: the project's own mode or the default */
function tlProj(key,pid){return tlLevel(key,"project",pid)||tlAcc(key).def}
/* agent kinds in use, in the order sessions first name them */
function tlAgents(){var seen={}, l=[]; D.sessions.forEach(function(s){if(!seen[s.agent]){seen[s.agent]=1; l.push(s.agent)}}); return l}
function tlKeys(){return D.integrations.list.map(function(g){return "int:"+g.id}).concat(D.tools.mcp.map(function(m){return "mcp:"+m.id}),D.tools.clis.map(function(c){return "cli:"+c.id}))}
function intGet(id){return D.integrations.list.filter(function(x){return x.id===id})[0]}
function tlTool(key){var k=key.split(":"), id=k[1];
 if(k[0]==="int"){var g=intGet(id); return g&&{key:key,kind:"int",id:id,name:g.name,icon:tlGlyph(g.glyph),sub:g.state==="off"?"연결 안 됨":g.account,state:g.state}}
 if(k[0]==="mcp"){var m=D.tools.mcp.filter(function(x){return x.id===id})[0]; return m&&{key:key,kind:"mcp",id:id,name:m.name,icon:I("server-stack"),sub:m.transport+" · 도구 "+m.tools+"개",state:m.state}}
 if(k[0]==="cli"){var c=D.tools.clis.filter(function(x){return x.id===id})[0]; return c&&{key:key,kind:"cli",skill:c.kind==="skill",id:id,name:c.name,icon:I(c.kind==="skill"?"spark":"cmd"),sub:(c.kind==="skill"?"Skill · "+c.ver:c.ver+" · 서버에서 실행"),state:c.state}}
 return null}
/* set or clear (same value again) one level, then save */
function tlSetLevel(key,lvl,id,v){var a=tlAcc(key), map=lvl==="project"?a.projects:lvl==="agent"?a.agents:a.sessions; if(map[id]===v) delete map[id]; else map[id]=v; save()}

/* three-state control. cur = explicit value ("" = unset), eff = the value it follows when unset (shown outlined).
   dis = true disables the whole control; capMode disables the options looser than it (a session cannot loosen its cap). */
function tlTri(attr,val,cur,eff,label,dis,capMode,capWhy){
 return '<div class="tl-tri'+(dis?" dis":"")+(cur?"":" inherit")+'" role="radiogroup" aria-label="'+esc(label)+'">'+["allow","ask","deny"].map(function(k){var on=cur===k, ghost=!cur&&eff===k, off=dis||(capMode&&TL_RANK[k]<TL_RANK[capMode]);
  return '<button type="button" role="radio" aria-checked="'+on+'" class="tl-opt o-'+k+(on?" on":"")+(ghost?" ghost":"")+(off&&!dis?" capped":"")+'" '+attr+'="'+esc(val)+'" data-v="'+k+'"'+(off?" disabled":"")+' title="'+(off&&capWhy?esc(capWhy)+": "+TL_SHORT[k]+"(으)로 풀 수 없습니다":TL_ST[k][0]+(on?" (다시 누르면 설정 해제)":""))+'">'+TL_SHORT[k]+'</button>'}).join("")+'</div>'}
/* effective result chip with its reason */
function tlEffChip(e){return '<span class="tl-eff o-'+e.mode+'"><i></i><b>'+TL_SHORT[e.mode]+'</b><span>'+esc(e.why)+'</span></span>'}

/* glyphs (were hmGlyph on Home) */
function tlGlyph(g){
 if(g==="cal"&&window.EMBER_ICONS&&EMBER_ICONS.calendar) return I("calendar");
 if(g==="mail"&&window.EMBER_ICONS&&EMBER_ICONS.envelope) return I("envelope");
 var p={cal:'<rect x="3.75" y="5.25" width="16.5" height="15" rx="3"/><path d="M3.75 9.75h16.5M8.25 3v4.5M15.75 3v4.5"/>',
  mail:'<rect x="3" y="5.25" width="18" height="13.5" rx="3"/><path d="m3.75 7.5 8.25 6 8.25-6"/>',
  line:'<path d="M4.5 13.5 10.5 19.5M4.5 9.75l9.75 9.75M6.75 6.75l10.5 10.5M10.5 4.5l9 9"/>'}[g];
 return p?'<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">'+p+'</svg>':I(g)}

/* ---------- 도구 접근 list for one project or one session (project settings, session sheet) ----------
   lvl "project": id = project id. lvl "session": id = session id; each row shows the effective mode and its reason. */
function tlScopeList(lvl,id){var s=lvl==="session"?sess(id):null;
 return ["int","mcp","cli"].map(function(kind){var keys=tlKeys().filter(function(k){return k.indexOf(kind+":")===0});
  return '<div class="ta-grp"><div class="ta-gh">'+I(TL_KIND[kind][1])+'<b>'+TL_KIND[kind][0]+'</b><span class="muted small">'+keys.length+'</span></div>'+keys.map(function(key){var t=tlTool(key), own=tlLevel(key,lvl,id), row;
   var link='<a class="ta-link" href="tools.html#'+key+'">도구 화면에서 보기</a>';
   if(lvl==="project"){var d=tlAcc(key).def, n=D.sessions.filter(function(x){return x.project===id}), c={allow:0,ask:0,deny:0}; n.forEach(function(x){c[tlEff(key,x).mode]++});
    var cap=(own?TL_ST[own][0]+" 설정":"설정 안 함 · 기본값 "+TL_ST[d][0])+(n.length?" · 세션 "+n.length+"개 중 허용 "+c.allow:"");
    row='<div class="col tl-an"><b class="ellipsis">'+esc(t.name)+'</b><span class="small muted ellipsis">'+cap+'</span>'+link+'</div>'+tlTri("data-taset",lvl+"|"+id+"|"+key,own,"",t.name+" 접근")}
   else{var capv=tlCap(key,s), e=tlEff(key,s), blocked=capv&&capv.mode==="deny", follow=capv?capv.mode:tlAcc(key).def, capWhy=capv?tlWhy(capv.lvl,capv.mode):"";
    var pv=tlLevel(key,"project",s.project), gv=tlLevel(key,"agent",s.agent);
    var src='프로젝트 '+(pv?TL_SHORT[pv]:"미설정")+' · '+esc(s.agent)+' '+(gv?TL_SHORT[gv]:"미설정");
    row='<div class="col tl-an"><b class="ellipsis">'+esc(t.name)+'</b><span class="small muted ellipsis">'+src+'</span>'+link+'</div>'+
     '<div class="ta-ctl">'+tlTri("data-taset",lvl+"|"+id+"|"+key,blocked?"":own,blocked?"deny":follow,t.name+" 접근",blocked,capv&&capv.mode,capWhy)+tlEffChip(e)+'</div>'}
   return '<div class="tl-arow ta-row'+(lvl==="session"&&tlCap(key,s)&&tlCap(key,s).mode==="deny"?" blocked":"")+'"><span class="'+(kind==="int"?"ta-logo":"tile sm-tile")+'">'+t.icon+'</span>'+row+'</div>'}).join("")+'</div>'}).join("")}
/* counts of effective modes for a session */
function tlSessCounts(s){var c={allow:0,ask:0,deny:0}; tlKeys().forEach(function(k){c[tlEff(k,s).mode]++}); return c}

"use strict";
/* ---------- tools (INTENT D58, owner 2026-11-27 and 2026-11-29) ----------
   ember-server's Tools section: integrations (moved here from the Home dashboard), MCP servers, and CLIs registered on the
   server. Every agent CLI runs on ember-server. A CLI registered on the server runs on the server, with the server's install
   and login; it is never installed or logged in per node. When a node's terminal meets that CLI's name, the call runs on the
   server and its input and output are relayed to the node's terminal.
   Access to each tool is set per project, per agent kind and per session (conversation): 허용 (allow), 요청 시 확인 (ask:
   every use waits for approval), 차단 (deny), or unset. A session gets the most restrictive of its project's, its agent's
   and its own setting (any 차단 wins, 확인 beats 허용); with all three unset the tool default applies. The model lives in
   toolacc.js, which project.html (settings, 도구 접근) and conversation.html (session 도구 접근) also load.
   Hash for captures: tools.html#int, #mcp, #cli filter the list; tools.html#int:github, #mcp:playwright, #cli:gh open that
   tool's access sheet (add /rules on an integration for its rules tab, e.g. #int:calendar/rules). */
var tlFilter="all", tlSel=null; /* tlSel = {key, tab:"access"|"rules", proj:"all"|projectId} */

/* summary for a row: effective mode over all sessions, and how many agent and session settings exist */
function tlSum(key){var c={allow:0,ask:0,deny:0}, a=tlAcc(key); D.sessions.forEach(function(s){c[tlEff(key,s).mode]++});
 var ex=Object.keys(a.agents).length+Object.keys(a.sessions).length, np=Object.keys(a.projects).length;
 return '<span class="tl-sum" title="세션 '+D.sessions.length+'개 실제 적용: 허용 '+c.allow+', 요청 시 확인 '+c.ask+', 차단 '+c.deny+' · 프로젝트 설정 '+np+(ex?", 에이전트와 세션 설정 "+ex:"")+'">'+
  ["allow","ask","deny"].map(function(k){return '<span class="tl-c o-'+k+(c[k]?"":" zero")+'"><i></i>'+TL_SHORT[k]+' '+c[k]+'</span>'}).join("")+
  (ex?'<span class="tl-c ex">'+I("user")+'개별 '+ex+'</span>':"")+'</span>'}
function tlAccBtn(key,label){return '<button class="btn sm tl-accbtn" data-tlacc="'+key+'" aria-label="'+esc(label)+' 접근 권한">'+I("shield")+'<span class="lbl">접근 권한</span></button>'}

/* ---------- screen ---------- */
function tlRender(){
 var L=D.integrations.list, T=D.tools, onInt=L.filter(function(g){return g.state==="on"}).length, onMcp=T.mcp.filter(function(m){return m.state==="on"}).length;
 var f=[["all","전체"],["int","연동 "+L.length],["mcp","MCP 서버 "+T.mcp.length],["cli","CLI & Skill "+T.clis.length]];
 var main='<main class="main tools">'+
 head("도구","ember-server에 등록한 연동, MCP 서버, CLI & Skill · 프로젝트, 에이전트, 세션마다 쓸 수 있는지 정합니다",null,"",{primary:'<button class="btn primary" data-tladd title="도구 추가" aria-label="도구 추가">'+I("plus")+'<span class="lbl">도구 추가</span></button>'})+
 '<div class="card tl-server"><div class="card-b"><div class="tl-srv-l"><span class="tile">'+I("server")+'</span><div class="col" style="min-width:0;gap:2px"><b>ember-server</b><span class="small muted">mac-mini · 모든 에이전트 CLI가 여기서 실행됩니다</span></div></div>'+
  '<p class="small muted tl-srv-note">서버에 등록한 CLI는 서버에서 실행됩니다. 노드 터미널에서 그 이름을 부르면 서버의 설치와 로그인으로 실행하고, 입력과 출력을 노드 터미널로 중계합니다.</p>'+
  '<div class="tl-srv-k"><div><b>'+onInt+'<small>/'+L.length+'</small></b><span class="small muted">연동 연결</span></div><div><b>'+onMcp+'<small>/'+T.mcp.length+'</small></b><span class="small muted">MCP 사용 가능</span></div><div><b>'+T.clis.length+'</b><span class="small muted">CLI & Skill</span></div></div></div></div>'+
 '<div class="seg scrollx tl-filter" role="tablist" aria-label="도구 종류">'+f.map(function(x){return '<button role="tab" aria-selected="'+(tlFilter===x[0])+'" data-tlf="'+x[0]+'" class="'+(tlFilter===x[0]?"on":"")+'">'+x[1]+'</button>'}).join("")+'</div>'+
 (tlFilter==="all"||tlFilter==="int"?tlIntSection():"")+
 (tlFilter==="all"||tlFilter==="mcp"?tlMcpSection():"")+
 (tlFilter==="all"||tlFilter==="cli"?tlCliSection():"")+
 '<p class="small muted tl-rule">'+I("shield")+'<span>세션에는 프로젝트, 에이전트, 세션 설정 가운데 가장 엄격한 값이 적용됩니다. 하나라도 차단이면 쓸 수 없고, 확인은 허용보다 앞섭니다. 요청 시 확인은 쓸 때마다 승인 대기로 묻습니다.</span></p>'+
 '</main>';
 render(shell("tools",main));
}
function tlSecHead(id,title,sub,btn){return '<div class="hm-sh tl-sh" id="sec-'+id+'"><div><h2>'+title+'</h2><span class="muted small">'+sub+'</span></div><div class="spacer"></div>'+(btn||"")+'</div>'}

/* integrations: the cards that were on the Home dashboard, with an access summary in the foot */
function tlIntSection(){var L=D.integrations.list, on=L.filter(function(g){return g.state==="on"}).length, warn=L.filter(function(g){return g.state==="warn"}).length;
 var f=D.integrations.flow, fm=f[0][1];
 var flow='<div class="card int-flow"><div class="card-b"><div class="hm-ch"><span class="hm-ico">'+I("repeat")+'</span><b>연동이 만든 일</b><div class="spacer"></div><span class="muted small">이번 주</span></div><div class="int-fl">'+
  f.map(function(x,i){return '<div class="int-fs"><span class="muted small">'+x[0]+'</span><b class="hm-num">'+x[1]+'</b><div class="int-fb"><i style="height:'+(x[1]/fm*100)+'%"></i></div></div>'+(i<f.length-1?'<span class="int-arr">'+I("chev")+'</span>':"")}).join("")+
  '</div><p class="muted small" style="margin:10px 0 0">GitHub CI 실패 5건 중 4건을 루틴이 받아 3건을 팀원이 고쳤고, 2건이 PR로 머지됐습니다.</p>'+
  '<div class="hm-insight">'+tlGlyph("cal")+'<span>회의 중에는 승인이 <b>'+D.homeStats.wait.meet+'배</b> 늦습니다. 캘린더 연동이 회의 동안 알림을 묶습니다.</span></div></div></div>';
 return '<section class="int-sec tl-sec">'+tlSecHead("int","연동",on+'개 연결 · '+(warn?warn+'개 주의 · ':"")+'외부 신호가 팀원의 일이 됩니다','<button class="btn sm" data-intadd>'+I("plus")+'연동 추가</button>')+
 '<div class="int-grid">'+L.map(intCard).join("")+flow+'</div></section>'}
function intCard(g){var st=INT_ST[g.state], big=g.id==="github";
 var body="";
 if(g.id==="github") body='<div class="int-ci" aria-label="최근 CI 14회">'+g.ci.map(function(v){return '<i class="'+(v?"ok":"fail")+'"></i>'}).join("")+'</div><div class="muted small" style="margin-top:4px">최근 CI 14회 · develop</div>';
 if(g.id==="calendar"){var tl=function(t){var p=t.split(":");return ((+p[0]+p[1]/60)-9)/10*100};
  body='<div class="int-day">'+g.day.map(function(d){return '<i class="'+d[2]+'" style="left:'+tl(d[0])+'%;width:'+(tl(d[1])-tl(d[0]))+'%" title="'+d[0]+'-'+d[1]+' '+d[3]+'"></i>'}).join("")+'<b class="int-now" style="left:'+tl("14:20")+'%"></b></div><div class="hm-heat-x muted"><span>9시</span><span>14시</span><span>19시</span></div>'}
 var stats=g.stats.length?'<div class="int-stats">'+g.stats.map(function(s){return '<div><b>'+s[1]+'</b><span class="muted small">'+s[0]+'</span></div>'}).join("")+'</div>':'<p class="muted small int-pitch">'+esc(g.scope)+'</p>';
 var rule=g.rules.filter(function(r){return r.on})[0]||g.rules[0];
 var act=g.state==="off"?'<button class="btn sm primary" data-intconnect="'+g.id+'">'+I("plus")+'연결</button>':g.state==="busy"?'<button class="btn sm" disabled><span class="spin"></span>연결 중</button>':g.state==="warn"?'<button class="btn sm primary" data-intconnect="'+g.id+'">'+I("refresh")+'다시 로그인</button>':'<button class="btn sm" data-intmanage="'+g.id+'">규칙</button>';
 return '<div class="card int-card int-'+g.id+(g.state==="off"?" is-off":"")+(big?" int-wide":"")+'"><div class="card-b"><div class="flex"><span class="int-logo">'+tlGlyph(g.glyph)+'</span><div class="col" style="min-width:0;gap:0"><b>'+g.name+'</b><span class="muted small int-acct">'+(g.state==="off"?"연결 안 됨":esc(g.account))+'</span>'+(g.state==="off"?"":'<span class="muted small">'+g.sync+' 동기화</span>')+'</div><div class="spacer"></div><span class="pill '+st[1]+'">'+st[0]+'</span></div>'+
 stats+body+
 '<div class="int-rule"><span class="int-when">'+esc(rule.when)+'</span>'+I("arrow")+'<span>'+esc(rule.then)+'</span></div>'+
 '<div class="tl-accrow">'+tlSum("int:"+g.id)+'</div>'+
 '<div class="flex int-foot">'+tlAccBtn("int:"+g.id,g.name)+'<div class="spacer"></div>'+act+'</div></div></div>'}

function tlMcpSection(){var M=D.tools.mcp;
 return '<section class="tl-sec">'+tlSecHead("mcp","MCP 서버","ember-server가 띄우고 허용된 세션의 에이전트 CLI에 붙입니다",'<button class="btn sm" data-tladd="mcp">'+I("plus")+'MCP 서버 추가</button>')+
 '<div class="card tl-list">'+M.map(function(m){var st=TL_STATE[m.state], key="mcp:"+m.id;
  return '<div class="tl-row'+(m.state==="off"?" is-off":"")+'"><span class="tile">'+I("server-stack")+'</span>'+
   '<div class="col tl-main"><div class="flex"><b class="ellipsis">'+esc(m.name)+'</b><span class="pill '+st[1]+'">'+st[0]+'</span></div><span class="mono muted ellipsis">'+esc(m.transport)+' · '+esc(m.cmd)+'</span><span class="small muted">도구 '+m.tools+'개 · '+esc(m.note)+'</span></div>'+
   '<div class="tl-side">'+tlSum(key)+tlAccBtn(key,m.name)+'</div></div>'}).join("")+'</div></section>'}

/* CLI & Skill (INTENT D59, FR-S18): registered CLIs and agent skills in one kind, because a CLI and its skill are often
   installed together. Only a CLI runs on the server and is relayed to node terminals; a skill is handed to the allowed
   sessions' agents. */
function tlCliSection(){var C=D.tools.clis, nc=C.filter(function(c){return c.kind!=="skill"}).length;
 return '<section class="tl-sec">'+tlSecHead("cli","CLI & Skill","CLI "+nc+"개 · Skill "+(C.length-nc)+"개 · ember-server에 한 번 등록하고, 프로젝트, 에이전트, 세션마다 쓸 수 있는지 정합니다",'<button class="btn sm" data-tladd="cli">'+I("plus")+'CLI 또는 Skill 등록</button>')+
 '<div class="card tl-list">'+C.map(function(c){var st=TL_STATE[c.state], key="cli:"+c.id, sk=c.kind==="skill";
  return '<div class="tl-row"><span class="tile">'+I(sk?"spark":"cmd")+'</span>'+
   '<div class="col tl-main"><div class="flex"><b class="mono tl-cliname">'+esc(c.name)+'</b><span class="pill sm tl-kind k-'+(sk?"skill":"cli")+'">'+(sk?"Skill":"CLI")+'</span><span class="small muted">'+esc(c.ver)+'</span><span class="pill '+st[1]+'">'+st[0]+'</span></div><span class="mono muted ellipsis">'+esc(c.path)+'</span><span class="small muted">'+esc(c.auth)+'</span>'+
   (sk?"":'<span class="tl-relay" title="노드 터미널에서 '+esc(c.name)+'을(를) 부르면 서버에서 실행하고 입력과 출력을 중계합니다">'+I("server")+'서버에서 실행 · 노드 터미널로 중계</span>')+'</div>'+
   '<div class="tl-side">'+tlSum(key)+tlAccBtn(key,c.name)+'</div></div>'}).join("")+'</div></section>'}
/* recommended skills for a CLI: how the list is kept is not decided (owner 2026-11-30: "나중에"), so the spot is a marked placeholder, no list */
function tlRecSkills(){return '<div class="tl-recsk"><div class="flex">'+I("spark")+'<b>추천 스킬</b><span class="pill sm orange">미정</span></div><p class="small muted">추천 스킬 목록: 관리 방식 미정 (#1242). CLI를 설치하면 함께 쓸 스킬을 여기에 보여 줍니다.</p></div>'}
/* register sheet (tools.html#cli/add): kind CLI or Skill, and for a CLI the recommended-skill spot */
var tlAddKind="cli";
function tlAddOpen(){var sk=tlAddKind==="skill";
 sheet('<div class="sheet-h"><span class="tile">'+I(sk?"spark":"cmd")+'</span><div class="col tl-sh-t"><b class="sheet-t">CLI 또는 Skill 등록</b><span class="small muted ellipsis">ember-server · mac-mini</span></div><button class="icon-btn sm" data-tlclose aria-label="닫기">'+I("close")+'</button></div>'+
  '<div class="tl-sbody tl-add"><div class="seg tl-tabs" role="tablist" aria-label="종류"><button role="tab" data-tladdk="cli" aria-selected="'+!sk+'" class="'+(sk?"":"on")+'">'+I("cmd")+'CLI</button><button role="tab" data-tladdk="skill" aria-selected="'+sk+'" class="'+(sk?"on":"")+'">'+I("spark")+'Skill</button></div>'+
  (sk?'<label class="snew-f"><span>스킬 폴더 (SKILL.md)</span><input class="field mono" value="~/.ember/skills/pr-review"></label><p class="small muted tl-intro">스킬은 서버에 한 번 등록하고, 허용된 세션의 에이전트에 전달합니다. 노드 터미널로 중계하지 않습니다.</p>':
  '<label class="snew-f"><span>명령 이름</span><input class="field mono" value="gh"></label><label class="snew-f"><span>서버의 경로</span><input class="field mono" value="/opt/homebrew/bin/gh"></label><p class="small muted tl-intro">서버의 설치와 로그인으로 실행합니다. 노드 터미널에서 이 이름을 부르면 서버에서 실행하고 입력과 출력을 중계합니다.</p>'+tlRecSkills())+
  '<div class="flex" style="margin-top:8px"><div class="spacer"></div><button class="btn sm" data-tlclose>취소</button><button class="btn sm primary" data-tlclose>등록</button></div></div>',"tlmodal")}
/* ---------- access sheet ---------- */
function tlOpen(key,tab){var t=tlTool(key); if(!t) return; tlSel={key:key,tab:tab||(tlSel&&tlSel.key===key?tlSel.tab:"access"),proj:(tlSel&&tlSel.key===key)?tlSel.proj:"all"}; if(t.kind!=="int") tlSel.tab="access"; tlDraw();
 var h="#"+key+(tlSel.tab==="rules"?"/rules":""); if(location.hash!==h&&history.replaceState) history.replaceState(null,"",h)}
function tlDraw(){var t=tlTool(tlSel.key); if(!t) return; var key=t.key, a=tlAcc(key), m=$(".modal.tlmodal"), keep=m?m.querySelector(".sheet").scrollTop:0;
 var st=t.kind==="int"?INT_ST[t.state]:TL_STATE[t.state];
 var tabs=t.kind==="int"?'<div class="seg tl-tabs" role="tablist"><button role="tab" aria-selected="'+(tlSel.tab==="access")+'" class="'+(tlSel.tab==="access"?"on":"")+'" data-tltab="access">접근 권한</button><button role="tab" aria-selected="'+(tlSel.tab==="rules")+'" class="'+(tlSel.tab==="rules"?"on":"")+'" data-tltab="rules">규칙과 계정</button></div>':"";
 var body=tlSel.tab==="rules"?intRules(intGet(t.id)):tlAccessBody(t,a);
 sheet('<div class="sheet-h"><span class="'+(t.kind==="int"?"int-logo tl-slogo":"tile")+'">'+t.icon+'</span><div class="col tl-sh-t"><b class="sheet-t ellipsis">'+esc(t.name)+'</b><span class="small muted ellipsis">'+TL_KIND[t.kind][0]+' · '+esc(t.sub||"")+'</span></div><div class="sheet-acts"><span class="pill '+st[1]+' hide-sm">'+st[0]+'</span></div><button class="icon-btn sm" data-tlclose aria-label="닫기">'+I("close")+'</button></div>'+
  '<div class="tl-sbody">'+tabs+body+'</div>',"tlmodal");
 m=$(".modal.tlmodal"); if(m) m.querySelector(".sheet").scrollTop=keep}
function tlAccessBody(t,a){
 var intro=t.skill?"ember-server에 등록한 스킬입니다. 허용된 세션의 에이전트에만 전달하고, 노드 터미널로 중계하지 않습니다.":t.kind==="cli"?"ember-server에 설치하고 로그인한 명령입니다. 노드 터미널에서 이 이름을 부르면 서버에서 실행하고, 입력과 출력을 노드 터미널로 중계합니다. 노드마다 설치하거나 로그인하지 않습니다.":
  t.kind==="mcp"?"ember-server가 이 MCP 서버를 띄우고, 허용된 세션의 에이전트 CLI에만 붙입니다.":"ember-server가 이 연동의 토큰을 갖고 있고, 허용된 세션만 씁니다.";
 var key=t.key, cnt=function(vals){var c={allow:0,ask:0,deny:0}; vals.forEach(function(v){c[v]++}); return '허용 '+c.allow+' · 확인 '+c.ask+' · 차단 '+c.deny};
 var agents=tlAgents();
 var projRows=D.projects.map(function(p){var own=a.projects[p.id]||"", n=D.sessions.filter(function(s){return s.project===p.id}).length;
  return '<div class="tl-arow"><span class="tile sm-tile">'+I("folder")+'</span><div class="col tl-an"><b class="ellipsis">'+esc(p.id==="unsorted"?"기본 프로젝트":p.name)+'</b><span class="small muted ellipsis">'+(own?"세션 "+n+"개에 "+(own==="deny"?"차단":own==="ask"?"최소 확인":"허용"):"설정 안 함 · 기본값 "+TL_ST[a.def][0])+'</span></div>'+tlTri("data-tlp",p.id,own,"",p.name+" 접근")+'</div>'}).join("");
 var agentRows=agents.map(function(g){var own=a.agents[g]||"", n=D.sessions.filter(function(s){return s.agent===g}).length;
  return '<div class="tl-arow">'+bot(g,"done",30)+'<div class="col tl-an"><b class="ellipsis">'+esc(g)+'</b><span class="small muted ellipsis">'+(own?"이 에이전트의 세션 "+n+"개에 "+(own==="deny"?"차단":own==="ask"?"최소 확인":"허용"):"설정 안 함 · 세션 "+n+"개")+'</span></div>'+tlTri("data-tlg",g,own,"",g+" 접근")+'</div>'}).join("");
 var list=D.sessions.filter(function(s){return tlSel.proj==="all"||s.project===tlSel.proj}).sort(function(x,y){return x.project<y.project?-1:x.project>y.project?1:0});
 var sessRows=list.map(function(s){var own=a.sessions[s.id]||"", cap=tlCap(key,s), e=tlEff(key,s), blocked=cap&&cap.mode==="deny";
  return '<div class="tl-arow ta-row'+(blocked?" blocked":"")+'">'+bot(s,30)+'<div class="col tl-an"><b class="ellipsis">'+esc(mname(s))+'</b><span class="small muted ellipsis">'+esc(s.title)+' · '+esc(s.agent)+'</span></div>'+
   '<div class="ta-ctl">'+tlTri("data-tls",s.id,blocked?"":own,blocked?"deny":(cap?cap.mode:a.def),mname(s)+" 접근",blocked,cap&&cap.mode,cap?tlWhy(cap.lvl,cap.mode):"")+tlEffChip(e)+'</div></div>'}).join("")||'<div class="empty">이 프로젝트에는 세션이 없습니다</div>';
 return '<p class="small muted tl-intro">'+intro+'</p>'+(t.kind==="cli"&&!t.skill?tlRecSkills():"")+
 '<div class="tl-meta"><div><span class="muted small">프로젝트 '+D.projects.length+'</span><b>'+cnt(D.projects.map(function(p){return a.projects[p.id]}).filter(Boolean))+(D.projects.filter(function(p){return !a.projects[p.id]}).length?" · 설정 안 함 "+D.projects.filter(function(p){return !a.projects[p.id]}).length:"")+'</b></div><div><span class="muted small">에이전트 '+agents.length+'</span><b>'+cnt(agents.map(function(g){return a.agents[g]}).filter(Boolean))+(agents.filter(function(g){return !a.agents[g]}).length?" · 설정 안 함 "+agents.filter(function(g){return !a.agents[g]}).length:"")+'</b></div><div><span class="muted small">세션 '+D.sessions.length+' (실제 적용)</span><b>'+cnt(D.sessions.map(function(s){return tlEff(key,s).mode}))+'</b></div></div>'+
 '<div class="tl-arow tl-def"><span class="tile sm-tile">'+I("gear")+'</span><div class="col tl-an"><b>기본값</b><span class="small muted">프로젝트, 에이전트, 세션 어디에도 설정이 없을 때 적용</span></div>'+tlTri("data-tldef","def",a.def,a.def,"기본값")+'</div>'+
 '<p class="small muted tl-intro tl-rule2">세션에는 세 단계 가운데 가장 엄격한 값이 적용됩니다. 하나라도 차단이면 차단, 확인은 허용보다 앞섭니다. 설정하지 않은 단계는 빠집니다.</p>'+
 '<h3 class="tl-h3">프로젝트</h3>'+projRows+
 '<h3 class="tl-h3">에이전트</h3><p class="small muted tl-intro">에이전트 종류마다 정합니다. 모든 프로젝트의 그 에이전트 세션에 적용됩니다.</p>'+agentRows+
 '<h3 class="tl-h3">세션</h3><p class="small muted tl-intro">대화 하나에만 적용합니다. 프로젝트나 에이전트보다 느슨하게 풀 수는 없습니다.</p>'+
 '<div class="seg scrollx tl-pf" role="tablist" aria-label="프로젝트로 거르기"><button data-tlpf="all" class="'+(tlSel.proj==="all"?"on":"")+'" aria-selected="'+(tlSel.proj==="all")+'" role="tab">전체 '+D.sessions.length+'</button>'+D.projects.map(function(p){var n=D.sessions.filter(function(s){return s.project===p.id}).length; return n?'<button data-tlpf="'+p.id+'" class="'+(tlSel.proj===p.id?"on":"")+'" aria-selected="'+(tlSel.proj===p.id)+'" role="tab">'+esc(p.short)+' '+n+'</button>':""}).join("")+'</div>'+
 sessRows}
function intRules(g){
 return '<div class="int-sheet"><div class="int-meta"><div><span class="muted small">계정</span><b>'+esc(g.account||"없음")+'</b></div><div><span class="muted small">마지막 동기화</span><b>'+(g.sync||"없음")+'</b></div><div><span class="muted small">권한</span><b>'+esc(g.scope)+'</b></div></div>'+
 '<h3>규칙</h3><p class="muted small">이 연동의 신호가 팀원에게 어떤 일을 맡기는지 정합니다. 규칙이 맡기는 세션도 접근 권한을 따릅니다.</p>'+
 g.rules.map(function(r,i){return '<div class="int-rrow"><div class="col" style="min-width:0;gap:2px"><div class="int-rule" style="margin:0"><span class="int-when">'+esc(r.when)+'</span>'+I("arrow")+'<span>'+esc(r.then)+'</span></div><span class="muted small">'+esc(r.n)+'</span></div><button class="switch'+(r.on?" on":"")+'" role="switch" aria-checked="'+r.on+'" data-intrule="'+g.id+':'+i+'" aria-label="규칙 켜기/끄기"></button></div>'}).join("")+
 '<div class="flex" style="margin-top:16px"><button class="btn sm" data-intsync="'+g.id+'">'+I("refresh")+'지금 동기화</button><div class="spacer"></div>'+(g.state==="off"?"":'<button class="btn sm danger" data-intoff="'+g.id+'">연결 끊기</button>')+'</div></div>'}
function tlCloseSheet(){closeSheet("tlmodal"); tlSel=null; if(/^#(int|mcp|cli):/.test(location.hash)&&history.replaceState) history.replaceState(null,"",location.pathname+location.search)}

/* ---------- hash, clicks ---------- */
function tlHash(){var h=decodeURIComponent(location.hash.slice(1)); if(/^cli\/add(:skill)?$/.test(h)){tlAddKind=/skill/.test(h)?"skill":"cli"; tlAddOpen(); return} var m=/^(int|mcp|cli):([\w-]+)(\/rules)?$/.exec(h);
 if(m){tlOpen(m[1]+":"+m[2],m[3]?"rules":"access"); return}
 if(/^(int|mcp|cli|all)$/.test(h)&&tlFilter!==h){tlFilter=h; tlRender()}
 if(!m&&$(".modal.tlmodal")){closeSheet("tlmodal"); tlSel=null}}
/* render() replaces the body, so the open sheet is drawn again and keeps its scroll position */
function tlRefresh(){var m=$(".modal.tlmodal"), keep=m?m.querySelector(".sheet").scrollTop:0; tlRender(); if(tlSel){tlDraw(); var n=$(".modal.tlmodal"); if(n) n.querySelector(".sheet").scrollTop=keep}}
function tlSetState(lvl,id,v){tlSetLevel(tlSel.key,lvl,id,v); tlRefresh()}
Ember.screens.tools={
 render:function(){var h=location.hash.slice(1); if(/^(int|mcp|cli)$/.test(h)) tlFilter=h; tlRender(); tlHash()},
 onHash:tlHash,
 onModalClose:function(m){if(m&&m.classList.contains("tlmodal")){tlSel=null; if(/^#(int|mcp|cli):/.test(location.hash)&&history.replaceState) history.replaceState(null,"",location.pathname+location.search)}},
 click:function(e,t){var a;
  if((a=t.closest("[data-tlf]"))){tlFilter=a.dataset.tlf; tlRender(); if(history.replaceState) history.replaceState(null,"",tlFilter==="all"?location.pathname:"#"+tlFilter); return true}
  if((a=t.closest("[data-tlacc]"))){tlOpen(a.dataset.tlacc,"access"); return true}
  if((a=t.closest("[data-intmanage]"))){tlOpen("int:"+a.dataset.intmanage,"rules"); return true}
  if((a=t.closest("[data-tlclose]"))){tlCloseSheet(); return true}
  if((a=t.closest("[data-tltab]"))){tlSel.tab=a.dataset.tltab; tlOpen(tlSel.key,tlSel.tab); return true}
  if((a=t.closest("[data-tlpf]"))){tlSel.proj=a.dataset.tlpf; tlDraw(); return true}
  if((a=t.closest("[data-tldef]"))){var acc=tlAcc(tlSel.key); if(a.dataset.v!==acc.def){acc.def=a.dataset.v; save(); tlRefresh(); toast("기본값: "+TL_ST[acc.def][0])} return true}
  if((a=t.closest("[data-tlp]"))){tlSetState("project",a.dataset.tlp,a.dataset.v); return true}
  if((a=t.closest("[data-tlg]"))){tlSetState("agent",a.dataset.tlg,a.dataset.v); return true}
  if((a=t.closest("[data-tls]"))){if(a.disabled) return true; tlSetState("session",a.dataset.tls,a.dataset.v); return true}
  if((a=t.closest("[data-intconnect]"))){var g=intGet(a.dataset.intconnect); g.state="busy"; tlRefresh(); setTimeout(function(){g.state="on"; g.sync="방금"; if(!g.account) g.account="ncmnd13"; g.rules.forEach(function(r){r.on=true; if(r.n==="연결 전"||r.n==="재인증 필요") r.n="방금 켜짐"}); save(); toast(g.name+" 연결했습니다 (데모)"); if(document.body.dataset.screen==="tools") tlRefresh()},1200); return true}
  if((a=t.closest("[data-intrule]"))){var p=a.dataset.intrule.split(":"), r=intGet(p[0]).rules[+p[1]]; r.on=!r.on; save(); tlRefresh(); return true}
  if((a=t.closest("[data-intsync]"))){intGet(a.dataset.intsync).sync="방금"; save(); toast("동기화했습니다 (데모)"); tlRefresh(); return true}
  if((a=t.closest("[data-intoff]"))){var g2=intGet(a.dataset.intoff); g2.state="off"; g2.sync=""; save(); tlCloseSheet(); tlRender(); toast(g2.name+" 연결을 끊었습니다"); return true}
  if(t.closest("[data-intadd]")){toast("연동 목록에서 골라 연결합니다 (데모)"); return true}
  if((a=t.closest("[data-tladdk]"))){tlAddKind=a.dataset.tladdk; tlAddOpen(); return true}
  if((a=t.closest("[data-tladd]"))&&a.dataset.tladd==="cli"){tlAddKind="cli"; tlAddOpen(); return true}
  if((a=t.closest("[data-tladd]"))){var k=a.dataset.tladd; toast((k==="mcp"?"MCP 서버":k==="cli"?"CLI 또는 Skill":"연동, MCP 서버, CLI 또는 Skill")+"를 등록합니다 (데모)"); return true}
 }};

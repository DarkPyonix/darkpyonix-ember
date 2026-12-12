"use strict";
/* ---------- PWA window (INTENT D59, FR-L41) ----------
   A web screen, from a registered CLI that serves one or made in a conversation (here the dashboard of conversation k1),
   opens by default in a second Ember window in PWA mode. The window is the toolkit webview widget from
   compose-multiplatform-core-extended (D58 "Webviews"); Ember's own chrome around it is not a webview (check-no-webview).
   앱으로 설치 builds an app from the screen in one of three build modes. Not built; issue #1243.
   Hash for captures: pwa.html (window), pwa.html#install (the 앱으로 설치 sheet), #install:offline or #install:native
   preselect a mode. */
(function(){
var r=document.documentElement, MQ=matchMedia("(prefers-color-scheme: dark)");
function theme(){var p="system"; try{p=localStorage.getItem("ember-mock-theme")||"system"}catch(e){} r.dataset.theme=p==="light"||p==="dark"?p:(MQ.matches?"dark":"light")}
theme(); MQ.addEventListener&&MQ.addEventListener("change",theme);
function I(n){return '<svg class="i" viewBox="0 0 24 24">'+EMBER_ICONS[n]+'</svg>'}
var MODES=[["online","globe","온라인 페이지","앱이 실시간 페이지를 불러옵니다. 가장 가볍고, 네트워크가 있어야 열립니다."],
 ["offline","circle-stack","오프라인 페이지","페이지 파일을 앱에 담아 네트워크 없이 엽니다."],
 ["native","cpu","네이티브 (dioxus-compose)","화면을 dioxus-compose로 다시 만듭니다. 웹뷰 없이 실행됩니다."]];
var mode="online";
var days=["월","화","수","목","금","토","일"], c=[4.1,5.2,3.8,6.0,5.5,2.1,3.4], x=[2.2,2.8,3.1,2.5,3.6,1.0,1.8], g=[1.0,0.8,1.4,1.1,0.9,0.4,0.7];
function dash(){var mx=Math.max.apply(null,c.map(function(v,i){return v+x[i]+g[i]}));
 return '<div class="wd"><h1>주간 사용량</h1><p class="sub">11월 24일부터 30일까지 · darkpyonix-ember</p>'+
 '<div class="wd-k"><div><span>토큰</span><b>51.4M</b></div><div><span>비용</span><b>$38.2</b></div><div><span>승인 대기 중앙값</span><b>2분 40초</b></div><div><span>완료한 작업</span><b>71</b></div></div>'+
 '<div class="wd-g"><div class="wd-c"><h2>하네스별 토큰 (M)</h2><div class="wd-bars">'+days.map(function(d,i){var t=c[i]+x[i]+g[i];
  return '<div><span style="display:flex;flex-direction:column;justify-content:flex-end;height:'+(t/mx*100)+'%;gap:2px"><i class="g" style="flex:'+g[i]+'"></i><i class="x" style="flex:'+x[i]+'"></i><i class="c" style="flex:'+c[i]+'"></i></span><small>'+d+'</small></div>'}).join("")+'</div></div>'+
 '<div class="wd-c"><h2>비용이 큰 세션</h2><ul class="wd-list"><li><span>ember-리더</span><b>$6.10</b></li><li><span>core-리더</span><b>$4.80</b></li><li><span>ember-디자인</span><b>$3.95</b></li><li><span>pyx-벤치</span><b>$2.20</b></li><li><span>ember-빌드</span><b>$1.75</b></li></ul></div></div></div>'}
function win(){
 return '<div class="pwa"><header class="pwa-top"><span class="pwa-lights" aria-hidden="true"><i></i><i></i><i></i></span>'+
 '<div class="pwa-t"><b class="ellipsis">주간 사용량 대시보드</b><a class="pwa-from small" href="conversation.html#k1">'+I("chat")+'ember-지식 대화에서 열림</a></div>'+
 '<div class="pwa-url" title="웹뷰 주소">'+I("globe")+'<span class="mono">ember://k1/usage-dashboard</span></div>'+
 '<span class="pill sm blue">PWA</span>'+
 '<button class="btn sm" data-a="reload" title="새로 고침" aria-label="새로 고침">'+I("refresh")+'</button>'+
 '<button class="btn sm primary pwa-inst" data-a="install" title="앱으로 설치">'+I("arrow-up-tray")+'<span class="lbl">앱으로 설치</span></button></header>'+
 '<div class="pwa-body"><div class="pwa-view" role="region" aria-label="웹뷰"><span class="pwa-wvtag">웹뷰 (툴킷 webview 위젯)</span>'+dash()+'</div></div></div>'}
function sheet(){var m=document.querySelector(".modal"); if(!m){m=document.createElement("div"); m.className="modal"; document.body.appendChild(m)}
 m.innerHTML='<div class="sheet card wide-sheet" role="dialog" aria-modal="true" aria-label="앱으로 설치"><div class="sheet-h"><span class="tile">'+I("arrow-up-tray")+'</span><div class="col" style="min-width:0;gap:0"><b class="sheet-t">앱으로 설치</b><span class="small muted ellipsis">주간 사용량 대시보드 · 빌드 모드를 고르세요</span></div><div class="spacer"></div><button class="icon-btn sm" data-a="close" aria-label="닫기">'+I("close")+'</button></div>'+
 '<div class="pi-b" role="radiogroup" aria-label="빌드 모드">'+MODES.map(function(o){return '<button class="pi-m'+(mode===o[0]?" on":"")+'" role="radio" aria-checked="'+(mode===o[0])+'" data-m="'+o[0]+'"><span class="tile">'+I(o[1])+'</span><span class="col"><b>'+o[2]+'</b><span class="small muted">'+o[3]+'</span></span><span class="pi-r"></span></button>'}).join("")+
 '<div class="pi-open"><div class="flex"><b class="small">아직 정하지 않은 것</b><span class="pill sm orange">#1243</span></div><p class="small muted">빌드한 앱을 어디에 설치하고 보여 줄지(OS 앱 목록, Ember 안, 둘 다), 네이티브 모드가 웹 페이지를 어떻게 dioxus-compose로 바꿀지는 아직 정하지 않았습니다.</p></div></div>'+
 '<div class="pi-foot"><div class="spacer"></div><button class="btn sm" data-a="close">취소</button><button class="btn sm primary" data-a="build">'+I("play")+'빌드하고 열기</button></div></div>'}
function close(){var m=document.querySelector(".modal"); if(m) m.remove(); if(/^#install/.test(location.hash)&&history.replaceState) history.replaceState(null,"",location.pathname)}
function hash(){var h=location.hash.slice(1), k=/^install(?::(online|offline|native))?$/.exec(h); if(k){if(k[1]) mode=k[1]; sheet()} else close()}
function toast(t){var e=document.createElement("div"); e.className="toast show"; e.textContent=t; document.body.appendChild(e); setTimeout(function(){e.remove()},2200)}
document.addEventListener("DOMContentLoaded",function(){document.body.innerHTML=win(); hash()});
addEventListener("hashchange",hash);
document.addEventListener("keydown",function(e){if(e.key==="Escape") close()});
document.addEventListener("click",function(e){var b=e.target.closest("[data-a],[data-m]"); if(!b){if(e.target.classList.contains("modal")) close(); return}
 if(b.dataset.m){mode=b.dataset.m; sheet(); return}
 var a=b.dataset.a; if(a==="install") sheet(); else if(a==="close") close(); else if(a==="reload") toast("페이지를 다시 불러옵니다 (데모)");
 else if(a==="build"){var n=MODES.filter(function(o){return o[0]===mode})[0][2]; close(); toast(n+" 모드로 빌드합니다 (데모)")}});
})();

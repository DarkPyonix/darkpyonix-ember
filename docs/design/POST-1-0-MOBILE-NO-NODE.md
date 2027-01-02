# 휴대폰 IDE: 결정과 남은 일 (`FR-W5`, #80)

> **2027-01-02 결정** [user, INTENT D73]. 휴대폰의 IDE는 vscode.dev처럼 휴대폰에서 실행하는 OSE 웹 빌드다
> (`FR-W5j`). 확장이 Node를 필요로 하는 부분은 앱 안의 WebAssembly 엔진에서 실행한다. 휴대폰은 컴퓨터의
> 편집기 서버를 열지 않는다. `FR-W5a`는 철회했다. `FR-W5j`는 `FR-W5c`도 대신한다 [leader 승인 2027-01-02]. 첫 판의 엔진은 웹뷰와 VS Code의 WASI
> 지원이다 [leader 승인 2027-01-02] (2.1절). Node가 필요한 확장은 아직 정하지 않았다. 아래에서 이 결정과 어긋나는 부분은 이 결정이 대신한다. 현재 요구 사항은 SPEC이 기준이다.

상태: 2026-12-23에 `develop`의 문서와 코드를 읽고 다시 썼다. 빌드와 실행은 하지 않았다. 처음 판은
2026-11-20의 설계였고, 그 제안문은 SPEC `FR-W5a`~`FR-W5i`, `NFR-W5a`와 INTENT D53에 들어갔다. 요구
사항은 SPEC이, VS Code 프로토콜 조사와 접근 비교는 `docs/design/MOBILE-NO-NODE.md`가 기준이다. 이
문서는 결정의 근거와 남은 순서만 적는다.

## 1. 지금 있는 것

> 아래는 2026-12-23의 코드다. 휴대폰의 중계 연결(`FR-W5c`)은 `FR-W5j`가 대신할 경로이며 [leader 승인 2027-01-02], `FR-W5j`를 만드는 PR이
> `FR-W5c`를 철회하고 이 경로를 지운다.

- 휴대폰의 IDE 선택지는 Ember 에디터 하나다. 앱의 창 하나 안에서 서버 중계로 컴퓨터의 OSE에 붙는다
  (`FR-W5c`, #1348). VS Code와 JetBrains는 휴대폰에서 보이지 않는다. 기억해 둔 선택이 그 둘이면 Ember
  에디터를 연다.
- 루프백 게이트웨이(`ember-units/ember-client/src/gateway/`)는 데스크톱의 도우미 프로세스에서 돈다
  (`FR-W5b`, D55). 휴대폰 프로세스 안에서 쓰는 코드는 없다. #1348이 부르는 곳이 없는 코드를 뺐고, 화면이
  생길 때 다시 넣는다.
- 웹뷰 검사는 Android 런처의 Kotlin과 Java 소스도 본다. `android/ide/`만 예외다 (`FR-W5i`, #1348).
- 실제 휴대폰에서 확인한 기록은 없다. iOS 클라이언트는 #1333이 다룬다.

## 2. 결정

| 질문 | 결정 | 이유 |
| --- | --- | --- |
| Q-M1 백엔드 | 휴대폰은 컴퓨터의 편집기 서버를 열지 않는다 [user, 2027-01-02, INTENT D73]. Rust 게이트웨이의 중계는 데스크톱만 쓴다 [leader 승인 2027-01-02]. `serve-web` 호환 Rust 백엔드는 지금 만들지 않는다 [user, 2026-11-29, D58] | 내부 프로토콜이 커밋마다 바뀌고, 확장 호스트를 다시 만드는 일은 E4가 막는다 |
| Q-M4 작업 사본의 목적지 | 사본을 뜬 컴퓨터로만 돌려보낸다 [leader, 2026-11-20] | 기준 해시가 그 컴퓨터의 파일에 대한 값이다 |
| Q-M5 언어 기능 | 노드에 언어 서버를 따로 두지 않는다 [leader, 2026-11-20] | 언어 기능은 OSE의 확장에서 온다 (D9a, D42) |
| Q-M6 IDE 화면 | 별도 Activity와 별도 프로세스 [leader, 2026-11-20]. 웹뷰는 툴킷의 `webview` 위젯이다 [leader, 2026-12-04] | 런처 프로세스에 웹뷰가 없어야 하고(`NFR-L2`), Ember는 플랫폼 웹뷰 코드를 갖지 않는다 |
| Q-M7 런타임 | OSE만으로 시작한다 [leader, 2026-11-20] | 기본 런타임이 OSE다 (D10) |
| Q-M8 선택지 | 휴대폰에서 열 수 없는 VS Code와 Gateway는 숨긴다 [leader, 2026-12-23]. 셋을 모두 보이고 Gateway만 비활성으로 두던 결정 [leader, 2026-11-20]을 바꾼다. #1348이 이렇게 만든다 | 누를 수 없는 항목을 두지 않는다. `FR-W5a`를 철회했으므로 VS Code는 계속 숨긴다 [provisional, INTENT D73] |
| Q-M10 기준 기기 | Android는 Galaxy Z Flip 4. iPhone은 iOS를 시작할 때 정한다 [leader, 2026-11-20] | 지금 실행에 쓰는 기기다 |
| Q-M11 상단 바 | IDE 화면의 자체 상단 바만 둔다 [leader, 2026-11-20] | 화면에 주입하던 프록시는 지워졌다 (#1184) |
| 순서 | `FR-W5j`(vscode.dev 방식)만 만든다 [user, 2027-01-02, INTENT D73]. `FR-W5a`는 철회했다 | SPEC "FR-W5 status and plan" |

휴대폰과 태블릿도 에이전트가 일하는 컴퓨터다. 데스크톱과의 차이는 Computer-use와 Mobile-use뿐이고, 에이전트 CLI
프로세스는 어느 쪽이든 서버에서 돈다 [user, 2026-11-27, INTENT D10, D58]. 휴대폰은 보기 전용이 아니다. 서버가 보내는
Mobile Use 작업(`FR-X10`)은 이 문서가 아니라 #80 밖에서 다룬다. 이 문서는 사람이 휴대폰에서 쓰는 IDE만 다룬다.

### 2.1 엔진

첫 판의 엔진은 웹뷰와 VS Code의 WASI 지원(`ms-vscode.wasm-wasi-core`, MIT)이다 [leader 승인 2027-01-02]. 웹 확장과 WASI로
컴파일한 프로그램이 실행된다. Node가 필요한 확장은 Edge.js의 QuickJS판을 안드로이드에서 시험한 뒤 정한다.
아직 만들지 않았다.

아래 표는 2027-01-02에 후보의 소스, 문서, 배포 파일을 읽은 결과다. 빌드와 실행은 하지 않았다.

| 후보 | 읽어서 안 것 |
| --- | --- |
| 웹뷰와 VS Code의 WASI | Node 코드는 실행하지 않는다. WASI 프로그램은 소켓과 자식 프로세스를 쓰지 못한다. 동기 호출에 `SharedArrayBuffer`가 필요하다 |
| Edge.js (Wasmer) | MIT. Android와 iOS용 배포 파일이 없다. WASIX 빌드에는 VS Code 서버가 확장 호스트에 연결할 때 쓰는 기능이 없다고 추정한다. Android arm64용 QuickJS 네이티브 빌드가 되는지는 모른다 |
| wasmtime과 Pulley | Node가 아니고 WASIX가 없다. Pulley에는 WebAssembly 스레드가 없다 |
| nodejs-mobile | Node 18이다. VS Code의 확장 호스트가 부르는 `module.registerHooks`가 없다 |
| WebContainers | 운영에 쓰려면 상용 라이선스가 필요하다 |

확인할 것:

1. Android WebView와 WKWebView에서 `SharedArrayBuffer`를 쓸 수 있는가. Android는 androidx.webkit 1.18.0의
   `Profile#setCrossOriginIsolatedAllowlist`가 있으나 어느 WebView 버전부터 되는지, 확장 호스트의 iframe과
   worker에도 적용되는지 모른다. iOS는 루프백 출처에서 된다는 제3자 보고만 있다. 없으면 웹 확장만 실행된다.
2. 스레드를 쓰는 WASI 언어 서버가 웹뷰에서 도는가.
3. Android arm64용으로 빌드한 Edge.js QuickJS판이 VS Code의 서버와 확장 호스트를 실행하는가, 메모리와
   시작 시간은 얼마인가. 이 결과로 Node가 필요한 확장을 정한다.

내려받은 확장이 App Store 지침 4.7의 플러그인으로 받아들여지는지는 어느 후보에서도 정해지지 않았다.

## 3. 소유자에게 남은 질문

- **Q-M2.** 오프라인의 첫 출시는 확장 없는 "제한 모드" 에디터로 충분한가. 추천: 충분하다. 화면에 제한
  모드라고 밝힌다. 내려받은 코드를 실행하지 않아 iOS에서도 낼 수 있다.
- **Q-M3.** 내려받은 웹 확장의 실행을 iOS에서도 내는가. 추천: Android에서만 낸다. App Review 2.5.2와 4.7의
  위험이 있다. 원격 모드는 D73으로 없어졌으므로 iOS에서 확장이 필요하면 이 답이 정한다.
- **Q-M9.** iOS를 언제 시작하는가. 리더의 순서는 Android의 `FR-W5j`가 Flip 4에서 통과한 뒤 [provisional, INTENT D73],
  #1333 안에서다. Apple 계정, 서명, 기기는 소유자의 몫이다.

## 4. 남은 일

| # | 일 | 기다리는 것 |
| --- | --- | --- |
| 1 | 엔진 확인: 2.1절의 세 가지 (`FR-W5j`) | 휴대폰 |
| 2 | vscode.dev 방식, 앱 안의 정적 서빙과 둘째 출처, VS Code의 WASI 지원, 확장 분류 (`FR-W5j`, `FR-W5b`, `FR-W5g`). 같은 PR이 휴대폰의 중계 경로를 지우고 `FR-W5c`를 철회한다 | 1, 웹뷰, 메모리 작업, compose-rust#59 |
| 3 | 에디터의 휴대폰 배치와 터치 선택, 화면 키보드 확인 | 휴대폰 |
| 4 | 작업 사본과 동기화 (`FR-W5d`, `FR-W5e`): 기준 해시, 제외, 한도, 충돌 | 화면은 Q-M2 |
| 5 | 오프라인 VS Code (`FR-W5f`): `ember-fs` 웹 확장 | 2, 4, Q-M3 |
| 6 | 측정 하네스와 첫 측정 (`NFR-W5a`) | 휴대폰 |
| 7 | iOS | #1333, Q-M9 |

## 5. 위험과 확인하지 못한 것

- Android WebView와 WKWebView가 `http://127.0.0.1`을 보안 컨텍스트로 다루는지 재지 않았다. 아니면 서비스
  워커가 뜨지 않아 VS Code의 확장 웹뷰가 그려지지 않는다. 2를 시작할 때 먼저 확인한다.
- WKWebView의 서비스 워커는 App-Bound Domains에서만 된다. 루프백이 그 도메인이 될 수 있는지 모른다. 안
  되면 iOS에는 Ember 에디터만 낸다.
- 앱이 배경으로 가면 앱 안의 서버와 연결이 끊길 수 있다. 돌아왔을 때의 동작은 재지 않았다.
- 오프라인 편집과 컴퓨터 쪽 변경이 겹칠 수 있다. 쓰기는 해시 전제 조건(`Expect::Sha256`)으로만 하고,
  어긋나면 양쪽 내용을 남기고 사람에게 묻는다.

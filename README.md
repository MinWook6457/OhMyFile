# OhMyFile

Windows와 macOS에서 쓰는 파일 검색기입니다. Everything처럼 파일·폴더 이름을 입력하는 즉시 찾고,
HWP·PDF·Office 문서의 **본문**까지 검색합니다.

- 백엔드: Rust (파일명 색인, 본문 색인 [tantivy], 문서 텍스트 추출, 실시간 변경 감지)
- 화면: [Tauri 2](https://tauri.app) + 순수 HTML/CSS/JS (프레임워크·번들러 없음, 약 60KB)
- 실행 파일 하나 (Windows 약 16MB). OS 내장 WebView(Windows WebView2, macOS WKWebView)를 씁니다.

## 내려받기

[Releases](https://github.com/MinWook6457/OhMyFile/releases/latest)에서 받습니다.

| 파일 | 설명 |
|---|---|
| `OhMyFile_x.y.z_x64-setup.exe` | Windows 설치형. 자동 업데이트를 지원합니다. |
| `OhMyFile_x.y.z_x64_portable.exe` | Windows 실행 파일 하나. 설치 없이 바로 실행합니다. |
| `OhMyFile_x.y.z_universal.dmg` | macOS (Apple Silicon·Intel 겸용) |

**자동 업데이트**: 실행 후 몇 초 뒤, 그리고 6시간마다 새 버전을 확인합니다.
새 버전이 있으면 아래 상태 표시줄에 `새 버전 x.y.z` 단추가 나타나고, 누르면 내려받아 설치한 뒤 다시 시작합니다.
설정 창의 `업데이트 확인`으로 직접 확인할 수도 있습니다. 업데이트 파일은 서명으로 검증하므로
서명이 맞지 않는 파일은 설치하지 않습니다.

## 기능

**파일명 검색**
- 수백만 개 파일에서 입력하는 즉시 결과 표시 (가상 스크롤, 결과 수 제한 없음)
- 이름·경로·크기·수정한 날짜 정렬
- 한글 자모 정규화(NFC) 처리. macOS에서 만든 파일 이름도 그대로 찾습니다.
- 실시간 반영: 파일이 생기거나 지워지면 바로 결과에 나타납니다.
- 색인은 디스크에 저장해 두므로 다음 실행부터는 바로 검색할 수 있습니다.

**본문 검색**
- 지원 형식: HWP(5.0), HWPX, PDF, DOCX, XLSX, PPTX, ODT/ODS/ODP, 텍스트·코드 파일
- 텍스트 인코딩 자동 판별 (UTF-8, UTF-16, EUC-KR/CP949)
- 한글은 두 글자 단위로 색인합니다. `계획`으로 검색하면 `사업계획서를`도 찾습니다.
- 결과마다 본문 일부를 보여 주고 검색어를 강조합니다.
- 바뀐 파일만 다시 색인합니다 (수정 시각·크기 비교).

**화면**
- 기본 글꼴은 앱에 내장된 Pretendard. 설치된 다른 글꼴로 바꿀 수 있음
- 글자 크기, 테마(시스템·밝게·어둡게) 변경
- 설정 창에서 바꾸면 바로 미리 보여 주고, 저장하지 않고 닫으면 되돌립니다.

## 검색 문법

| 입력 | 의미 |
|---|---|
| `보고서 2024` | 두 단어 모두 포함 (대소문자 무시) |
| `jpg\|png` | 둘 중 하나 |
| `!임시` | 제외 |
| `"연간 계획"` | 공백을 포함한 그대로 |
| `*.hwp`, `보고서?.pdf` | 와일드카드 (이름 전체와 비교) |
| `ext:pdf;hwp;docx` | 확장자 |
| `size:>10mb`, `size:<500kb` | 크기 |
| `file:`, `folder:` | 파일만 / 폴더만 |
| `path:프로젝트`, `docs\보고` | 경로에 포함 (구분자가 들어가면 경로 검색) |
| `regex:^IMG_\d+` | 정규식 |

본문 모드에서는 `예산 집행`(두 단어 모두), `"연구 계획"`(붙어 있는 구절), `!초안`(제외),
`ext:hwp;pdf`(형식 제한), `valid*`(영문 접두어)를 쓸 수 있습니다.

## 단축키

| 키 | 동작 |
|---|---|
| `Ctrl+1` / `Ctrl+2` | 파일명 / 본문 모드 |
| `↑` `↓` `PgUp` `PgDn` | 결과 이동 |
| `Enter`, 더블클릭 | 열기 |
| `Ctrl+Enter` | 탐색기(Finder)에서 보기 |
| `Ctrl+Shift+C` | 전체 경로 복사 |
| `Ctrl+,` | 설정 |
| `F5` | 다시 검색 |
| `Esc` | 검색어 지우기 |

macOS에서는 `Ctrl` 대신 `⌘`입니다.

## 빌드

준비물: [Rust](https://rustup.rs) (stable), Node.js 18 이상(번들 만들 때만).
Windows는 WebView2 런타임이 필요합니다 (Windows 10/11에는 기본 설치됨).

```powershell
# 실행 파일만 (src-tauri/target/release/ohmyfile.exe)
cd src-tauri
cargo build --release

# 설치 파일 (Windows: MSI·NSIS, macOS: .app·.dmg)
cd ..
npx --yes @tauri-apps/cli@^2 build
```

macOS에서 Apple Silicon·Intel 겸용 빌드:

```sh
rustup target add aarch64-apple-darwin x86_64-apple-darwin
npx --yes @tauri-apps/cli@^2 build --target universal-apple-darwin
```

배포 방법은 아래 [릴리스 배포](#릴리스-배포)를 보세요.

테스트: `cd src-tauri && cargo test --lib`

문서 추출만 따로 확인: `cargo run --release --example extract -- 파일1.hwp 파일2.pdf`

검색 속도 측정: `cargo run --release --example search_bench -- files.idx C:\` (색인을 만들 때와 같은 폴더를 지정)

## 설정과 데이터 위치

| | Windows | macOS |
|---|---|---|
| 데이터 폴더 | `%LOCALAPPDATA%\com.ohmyfile.desktop` | `~/Library/Application Support/com.ohmyfile.desktop` |

- `settings.json`: 색인할 폴더, 제외 목록, 본문 색인 대상 확장자, 최대 파일 크기
- `files.idx`: 파일명 색인(바뀐 것이 있으면 30분마다와 종료할 때 저장), `content/`: 본문 색인, `ohmyfile.log`: 로그
- 환경 변수 `OHMYFILE_DATA_DIR`로 데이터 폴더를 바꿀 수 있습니다 (테스트용).
- 화면 설정(글꼴·크기·테마)은 WebView 저장소에 따로 보관합니다.

기본값:
- 파일명 색인: Windows는 모든 고정 드라이브, macOS는 홈 폴더와 `/Applications`
- 본문 색인: 바탕화면·문서·다운로드 폴더 (`node_modules`, `.git`, `AppData` 등은 제외)

## 릴리스 배포

1. `src-tauri/Cargo.toml`의 `version`을 올립니다 (앱 버전은 여기 한 곳에서만 정합니다).
2. 커밋한 뒤 같은 버전의 태그를 올립니다.
   ```powershell
   git tag v0.2.0
   git push origin main v0.2.0
   ```
3. `.github/workflows/release.yml`이 Windows·macOS를 빌드하고, 설치 파일, 업데이트 파일과 서명,
   `latest.json`을 릴리스에 올립니다. 설치된 앱은 이 `latest.json`을 보고 업데이트합니다.

main에 올릴 때도 같은 워크플로가 릴리스 없이 빌드만 해서 Rust 빌드 캐시를 채워 둡니다.
GitHub는 태그 빌드가 이전 태그의 캐시를 쓰지 못하게 하므로, 이 캐시 덕분에 릴리스 빌드는 바뀐 부분만 다시 컴파일합니다.

업데이트 서명 키:
- 저장소 Secrets에 `TAURI_SIGNING_PRIVATE_KEY`(개인 키 내용)와 `TAURI_SIGNING_PRIVATE_KEY_PASSWORD`가 있어야 합니다.
- 공개 키는 `src-tauri/tauri.conf.json`의 `plugins.updater.pubkey`에 들어 있습니다.
- **개인 키를 잃어버리면 이미 설치된 앱에 더는 업데이트를 보낼 수 없습니다.** 따로 백업해 두세요.

## 성능 참고

개발 PC(Windows 11, NVMe, 릴리스 빌드)에서 C 드라이브 전체(파일 343만 개, 폴더 63만 개)를 대상으로 잰 값입니다.

| 항목 | 시간 |
|---|---|
| 첫 전체 스캔 | 약 67초 |
| 다음 실행 때 저장된 색인 불러오기 | 1.2~1.9초 |
| 새 검색 (`report`, `보고서`, `ext:pdf`, `*.hwp`) | 12~19ms |
| 이어서 입력 (`보고` → `보고서`, 직전 결과 안에서 검색) | 약 1ms 이하 |
| 경로 검색 (`windows\sys`) | 약 210ms |
| 빈 검색어, 406만 개 전체를 이름순 / 수정 날짜순 | 25ms / 100~120ms |
| 본문 색인 (문서·코드 9,500개, 첫 실행) | 약 43초 |

본문 색인은 백그라운드에서 진행되며, 진행률은 아래 상태 표시줄에 나옵니다.

## 알려진 제한

- **Windows 첫 스캔 속도**: 디렉터리를 하나씩 읽는 방식입니다. Everything처럼 NTFS MFT를 직접 읽지 않으므로 첫 스캔은 Everything보다 느립니다 (관리자 권한이 필요 없는 대신).
- **macOS**: 서명·공증이 안 된 빌드라 처음 열 때 Gatekeeper 경고가 뜹니다 (우클릭 → 열기). 다른 앱 폴더나 메일 등을 색인하려면 시스템 설정 → 개인정보 보호 → 전체 디스크 접근 권한을 줘야 합니다. macOS 빌드는 실기기에서 아직 검증하지 않았습니다.
- **HWP**: HWP 5.0 본문 텍스트를 읽습니다. 배포용 문서는 미리 보기 텍스트(앞부분)만, 암호가 걸린 문서는 색인하지 않습니다. HWP 3.x 이하는 지원하지 않습니다. 실제 .hwp 파일로는 아직 충분히 시험하지 못했습니다.
- **PDF**: 글자가 텍스트로 들어 있는 PDF만 읽습니다. 스캔한 이미지 PDF는 OCR이 없어서 본문이 비어 있습니다.
- OneDrive 등 클라우드 전용(내려받지 않은) 파일은 본문을 읽지 않습니다 (다운로드가 일어나지 않도록).

## 앞으로 할 일

- Windows NTFS MFT/USN 저널을 이용한 빠른 첫 스캔 (관리자 권한 사용 시)
- 전역 단축키로 창 불러오기, 트레이 상주
- 스캔 PDF OCR, 미리 보기 창

## 구조

```
ui/                 화면 (index.html, style.css, app.js, theme.js)
src-tauri/src/
  main.rs           Tauri 명령 연결
  engine.rs         서비스 묶음, 실시간 감지, 상태 이벤트
  fileindex.rs      파일명 색인 (고정 크기 노드 + 문자열 아레나, 병렬 스캔, 저장/불러오기)
  files.rs          파일명 검색 서비스 (결과 페이지, 실시간 반영)
  query.rs          검색 문법 파서
  content.rs        본문 색인 (tantivy), 증분 동기화, 발췌문
  tokenizer.rs      한글·한자·가나 2-gram 토크나이저
  extract.rs        문서 텍스트 추출 (PDF, OOXML, ODF, 텍스트)
  hwp.rs            HWP 5.0 파서
  fonts.rs          설치된 글꼴 목록
  config.rs         settings.json
```

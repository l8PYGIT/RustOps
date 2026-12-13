# RustOps — Master Architecture & Implementation Plan

نسخه سند: 1.0 | وضعیت: طرح پیشنهادی، هنوز پیاده‌سازی نشده

## 1. چشم‌انداز و محدوده
RustOps یک پلتفرم Local-first برای مدیریت سرور لینوکس و دیپلوی از Git است. ابتدا Server Manager و سپس PaaS سبک شبیه Vercel. هدف اولیه Ubuntu 24.04/Debian، تک‌سرور و یک مدیر است. پروژه‌های موجود بدون تغییر مسیر یا توقف شناسایی و سپس با تأیید مدیر Adopt می‌شوند. Docker، Compose، Systemd، Python و Supervisor پشتیبانی می‌شوند. Python محیط build/runtime است و چرخه عمر آن با Systemd مدیریت می‌شود. سرویس‌های شبکه و VPN الزاماً کانتینری نمی‌شوند.

### الزامات غیرعملکردی
- هدف RAM مجموع پنل و agent در idle: 30–80 MiB؛ CPU کمتر از 1% یک هسته؛ این اعداد هدف بنچمارک هستند نه تضمین.
- بدون Redis، Node runtime، دیتابیس خارجی یا Kubernetes برای خود پنل.
- یک build همزمان، صف محدود، timeout، محدودیت CPU/RAM و فضای دیسک؛ build ترجیحاً خارج از سرور production.
- عدم اختلال در سرویس‌های موجود هنگام نصب و discovery؛ عدم حذف خودکار داده.
- UI و CLI از یک API استفاده کنند؛ عملیات طولانی durable و قابل پیگیری باشند.

## 2. معماری و تکنولوژی
```mermaid
flowchart TD
  UI[Embedded Svelte UI / CLI] --> API[Axum API - unprivileged]
  API --> DB[(SQLite WAL)]
  API --> REG[Registry / Discovery / Jobs / Deploy]
  REG --> AG[Restricted Agent via Unix Socket]
  AG --> D[Docker / Compose]
  AG --> S[Systemd / Supervisor]
  AG --> N[Nginx / Host inventory]
  REG --> B[Isolated build worker]
  B --> G[Git repositories]
```
Modular monolith با دو پردازش اصلی (server و privileged agent)، و worker ایزوله برای build. Rust/Axum/Tokio، SQLx/SQLite WAL، Svelte/TypeScript/Tailwind/shadcn-svelte، rust-embed، Bollard، zbus، Git CLI، uv، sysinfo/procfs، Serde/TOML، Clap، tracing، Argon2id، XChaCha20-Poly1305، SSE و در آینده WebSocket/PTTY (PTY). تست Cargo و Playwright. فرانت در CI کامپایل و داخل باینری embed شود.

## 3. ساختار سورس
```text
rustops/
  Cargo.toml
  crates/
    rustops-core/
    rustops-server/
    rustops-agent/
    rustops-cli/
    rustops-db/
    rustops-runtime/
      src/{docker,compose,systemd,supervisor,python}.rs
    rustops-discovery/
    rustops-deploy/
    rustops-git/
    rustops-network/
    rustops-monitor/
    rustops-backup/
    rustops-security/
  web/{src,components,routes}/
  migrations/
  templates/
  packaging/{systemd,install.sh}/
  tests/
  docs/
  README.md
```
در MVP تنها core/server/agent/runtime/db و CLI ضروری‌اند؛ بقیه ابتدا module باشند و در صورت نیاز جدا شوند.

## 4. نصب و فایل‌ها
```text
/usr/local/bin/{rustops,rustops-agent}
/etc/rustops/{config.toml,secrets.key}
/var/lib/rustops/{rustops.db,jobs,logs,discovery,repositories}
/run/rustops/agent.sock
/srv/rustops/{apps,releases,stacks,data,backups,archive}
```
دو unit به نام rustops.service و rustops-agent.service؛ نصب native، کاربر اختصاصی، umask 077، bind روی 127.0.0.1، دسترسی اولیه از SSH tunnel. نصب و upgrade idempotent؛ uninstall به صورت پیش‌فرض داده‌ها را حفظ کند. هیچ تغییری در Nginx، firewall یا Docker موجود بدون تأیید انجام نشود.

## 5. Discovery و Registry
منابع: Docker containers/images/volumes/networks، Compose labels و مسیر فایل، Systemd units/cgroups/PID/working directory، Supervisor XML-RPC، Git root/branch/commit، Python venv/pyproject/requirements، پورت‌ها و listen addresses، Nginx domains/upstreams، PostgreSQL instances، cron/timers، مسیرها و حجم فایل‌ها. اسکن محدود به مسیرهای مجاز، بدون دنبال کردن symlink یا mount خارجی، با timeout و سقف خروجی. محتوای env، کلیدها و command line حساس ثبت نشود.

Pipeline: scan → normalize → correlate PID/cgroup/port/path/domain → inventory → review → adopt. روابط با evidence و confidence ذخیره شوند؛ نام مشابه دلیل یکی بودن پروژه نیست. عدم مشاهده پردازش دلیل بلااستفاده بودن نیست.

مدل مالکیت: Discovered (فقط مشاهده)، Adopted (مدیریت محدود با اجازه)، Managed (دیپلوی کامل)، External (زیرساخت خارجی)، Archived. تغییر مالکیت صریح و audit شود. پروژه می‌تواند چند سرویس با runtime متفاوت داشته باشد.
```rust
pub enum Runtime { Docker, Compose, Systemd, Python, Supervisor, Native }
pub enum Ownership { Discovered, Adopted, Managed, External, Archived }
pub struct Project {
    pub id: String,
    pub name: String,
    pub ownership: Ownership,
    pub working_dir: std::path::PathBuf,
    pub repository: Option<String>,
    pub branch: Option<String>,
    pub services: Vec<Service>,
    pub domains: Vec<Domain>,
    pub dependencies: Vec<String>,
}
```
نمونه‌های Rust در این سند قرارداد مفهومی هستند و به تعریف typeهای دیگر نیاز دارند.

## 6. Runtime adapters
```rust
#[async_trait::async_trait]
pub trait RuntimeAdapter: Send + Sync {
    fn capabilities(&self) -> Capabilities;
    async fn discover(&self) -> Result<Vec<Service>>;
    async fn status(&self, service: &Service) -> Result<ServiceStatus>;
    async fn start(&self, service: &Service) -> Result<()>;
    async fn stop(&self, service: &Service) -> Result<()>;
    async fn restart(&self, service: &Service) -> Result<()>;
    async fn logs(&self, service: &Service, limit: usize) -> Result<Vec<LogEntry>>;
    async fn metrics(&self, service: &Service) -> Result<ResourceUsage>;
}
```
Docker: Bollard؛ Compose: CLI با argv و فایل اعتبارسنجی‌شده؛ Systemd: D-Bus؛ Supervisor: XML-RPC محدود؛ Python: uv + Systemd؛ Native: Systemd. قابلیت‌های پشتیبانی‌نشده با خطای typed گزارش شوند. برای هر سرویس قفل عملیات و بررسی وضعیت بعد از عمل. سرویس‌های حیاتی SSH، firewall، خود پنل و agent از stop/delete عمومی مستثنی شوند.

## 7. Git و انتقال پروژه‌ها
دو مسیر: Import Existing و Deploy from Git. ریپازیتوری private جدا برای هر پروژه متعلق به کاربر و یک repo زیرساخت. برای نرم‌افزار شخص ثالث ثبت نسخه و manifest کافی است؛ مجوز انتشار بررسی شود. Import از staging copy انجام شود، نه تغییر مستقیم پوشه production. بررسی remote، branch، تغییرات uncommitted، فایل‌های staged و کل تاریخچه با Gitleaks؛ نمایش diff و تأیید قبل از push. اگر secret قبلاً commit شده، rotate و پاکسازی تاریخچه با برنامه جداگانه. deploy key محدود، host key verification، عدم ثبت token در URL/log. Git جایگزین بکاپ داده نیست.
```gitignore
.env
.env.*
!.env.example
*.pem
*.key
*.db
*.sqlite3
*.sql
*.log
.venv/
venv/
__pycache__/
node_modules/
backups/
```
این الگو نقطه شروع است؛ migration SQL معتبر و سایر فایل‌های سورس لازم باید با review مستثنی شوند. دیتابیس، VPN credentials، media خصوصی و backup به Git نروند.

## 8. Deployment engine
Queued → Fetch immutable commit → Validate → Build → Release → Activate → Health check → Success یا Rollback/Failed. ثبت commit SHA، artifact digest، زمان، log، previous release، health result. صف durable در SQLite، lease و heartbeat، recovery پس از crash، cancellation و idempotency key. پس از crash قبل از retry وضعیت واقعی runtime reconcile شود. قفل هر پروژه و قفل تغییر Nginx؛ یک build همزمان روی سرور فعلی.

Python: محیط مجزا برای هر release، uv sync --locked در صورت وجود lockfile، اجرای مستقیم executable محیط با کاربر اختصاصی Systemd؛ current symlink اتمیک و restart کنترل‌شده. Compose: project name ثابت، image digest و manifest نسخه‌بندی‌شده، volume پایدار خارج از release. Rollback کد و image به نسخه قبلی، نه rollback خودکار دیتابیس. migration ناسازگار نیاز به بکاپ و تأیید دارد. zero downtime تضمین نیست؛ برای MVP maintenance window قابل قبول است. health check HTTP/TCP/process با timeout و retry محدود؛ برای bot از process و readiness مناسب استفاده شود.

### rustops.toml — Python (مثال، نه تنظیمات واقعی سرور)
```toml
[project]
name = "ostavpn"
runtime = "python"
[git]
branch = "main"
auto_deploy = false
[build]
python = "3.12"
dependency_manager = "uv"
[service]
command = [".venv/bin/uvicorn", "main:app", "--host", "127.0.0.1", "--port", "8000"]
restart = "on-failure"
[network]
port = 8000
domain = "app.example.com"
ssl = true
[healthcheck]
type = "http"
path = "/health"
interval = 30
timeout = 5
[resources]
memory_max = "512M"
[deployment]
keep_releases = 3
rollback_on_failure = true
```
### Compose
```toml
[project]
name = "pasarguard"
runtime = "compose"
[compose]
file = "docker-compose.yml"
[deployment]
pull_images = true
keep_releases = 2
rollback_on_failure = true
```
### Adopt Systemd
```toml
[project]
name = "wiremanager"
runtime = "systemd"
[systemd]
unit = "wiremanager.service"
adopt_existing = true
[deployment]
enabled = false
```
Manifest نسخه schema داشته باشد؛ ورودی repo غیرقابل اعتماد است و اجازه تعیین privilege، mount حساس یا unit دلخواه ندارد. سیاست host بر manifest اولویت دارد.

## 9. دیتابیس و ذخیره‌سازی
SQLite WAL، foreign_keys، busy_timeout، migration نسخه‌بندی‌شده. جدول‌ها:
| Table | مسئولیت |
|---|---|
| users, sessions | ورود، session expiry/revocation |
| hosts | میزبان و قابلیت‌ها |
| projects, services | مالکیت، runtime، شناسه خارجی، وضعیت |
| repositories | remote پاکسازی‌شده، branch، credential reference |
| deployments, releases | commit، digest، وضعیت، نسخه قبلی |
| domains | domain، upstream، مالکیت config |
| secrets | ciphertext، nonce، key version |
| jobs | state، lease، attempts، idempotency key |
| backups | artifact، checksum، وضعیت restore test |
| dependencies | رابطه، evidence، confidence |
| discovery_items | snapshot، source، last_seen |
| metrics | نمونه‌های محدود و aggregate |
| audit_logs | actor، action، target، result، timestamp |

شناسه یکتا، index روی project_id/state/created_at؛ unique روی runtime external identity. لاگ حجیم در SQLite ذخیره نشود؛ Journald/Docker برای runtime و فایل محدود برای build. بکاپ SQLite با online backup API، نه کپی خام فایل در حالت WAL. metrics کوتاه‌مدت و retention قابل تنظیم.

## 10. API v1 و CLI
```http
GET /api/v1/system/info
GET /api/v1/system/metrics
POST /api/v1/discovery/scan
GET /api/v1/discovery/results
GET /api/v1/projects
POST /api/v1/projects
POST /api/v1/projects/:id/adopt
GET /api/v1/services
POST /api/v1/services/:id/start
POST /api/v1/services/:id/stop
POST /api/v1/services/:id/restart
GET /api/v1/services/:id/logs
POST /api/v1/projects/:id/deploy
GET /api/v1/deployments/:id
POST /api/v1/deployments/:id/rollback
GET /api/v1/docker/containers
GET /api/v1/docker/images
GET /api/v1/docker/volumes
GET /api/v1/domains
POST /api/v1/domains
POST /api/v1/cleanup/plan
POST /api/v1/cleanup/execute
GET /api/v1/backups
POST /api/v1/backups
GET /api/v1/jobs/:id
POST /api/v1/jobs/:id/cancel
GET /api/v1/events
```
عملیات طولانی HTTP 202 + job ID؛ error schema ثابت، pagination، request ID، SSE reconnect و bounded buffer. مجوز هر resource سمت server بررسی شود. مسیرها مفهومی‌اند؛ syntax router با نسخه Axum تطبیق داده شود.
```bash
rustops status
rustops scan
rustops projects list
rustops project adopt ostavpn
rustops service restart ostavpn
rustops logs ostavpn --follow
rustops deploy ostavpn
rustops rollback ostavpn
rustops backup create ostavpn
rustops cleanup --dry-run
rustops doctor
```

## 11. UI / UX
ظاهر مینیمال شبیه Vercel/Linear، dark/light، responsive، وضعیت واضح و accessible. Sidebar: Overview, Projects, Deployments, Services, Docker, Domains, Databases, Storage, Backups, Cleanup, Settings. Overview: CPU/RAM/Swap/Disk، سرویس failed، backup failure، پروژه‌ها، آخرین deploy. Project detail: Overview, Deployments, Logs, Environment, Domains, Resources, Backups, Settings. Discovery: شواهد، confidence، انتخاب Adopt. Cleanup: اندازه تخمینی، ریسک، دلیل، وابستگی، dry run و تأیید. Log viewer: tail، search، pause، reconnect، escape HTML، redact secrets. هیچ دکمه عملیاتی بدون backend و مجوز فعال نباشد.

## 12. امنیت و threat model
- Web server بدون root و بدون عضویت docker group؛ agent جدا با Unix socket محدود و SO_PEERCRED، پروتکل versioned و typed، سقف پیام و timeout.
- Agent تنها operation مشخص با target allowlist مستقل از DB قابل تغییر توسط web؛ هیچ shell دلخواه، path traversal یا unit arbitrary. مسیر canonical و کنترل symlink/TOCTOU؛ تغییرات فایل اتمیک.
- Docker socket معادل root است؛ policy برای منع privileged، host namespace، mount حساس، device/capability اضافی و socket mount. Compose کاملِ غیرقابل اعتماد اجرا نشود؛ validate effective config. برای پروژه‌های شبکه نیازمند privilege، فقط adoption محدود با تأیید مدیر.
- Build code غیرقابل اعتماد است؛ worker غیر root، ایزوله، بدون socket و secrets مدیریتی، quota، timeout، محدودیت شبکه؛ ترجیح CI خارجی. build و runtime credentials جدا.
- Argon2id، session cookie HttpOnly/SameSite/Secure در HTTPS، CSRF، rate limit، session expiry، تأیید مجدد عملیات حساس؛ عدم credential پیش‌فرض. دسترسی از SSH tunnel یا VPN؛ انتشار عمومی پیش‌فرض ممنوع.
- XChaCha20-Poly1305 با nonce یکتا و key خارج DB، permission محدود و key backup/rotation؛ secret فقط هنگام نیاز، عدم نمایش در log، عدم ارسال به frontend مگر جریان مجاز. encryption at rest مانع root compromise نیست.
- webhook امضاشده، replay protection، branch allowlist؛ auto-deploy پیش‌فرض خاموش.
- audit actor/action/target/result؛ عدم ثبت secret؛ export خارج میزبان برای مقاومت بیشتر در برابر دستکاری. dependency audit، release checksum/signature، تست privilege escalation و SSRF (health checks فقط مقصد مجاز).

## 13. Nginx و SSL
Nginx فعلی حفظ شود؛ در MVP فقط discovery. سپس فایل‌های اختصاصی RustOps در include جدا؛ validate domain و upstream، جلوگیری از injection، backup → generate → nginx -t → atomic apply → reload → verify → rollback. تغییر همزمان ممنوع. SSL با Certbot موجود پس از رفع خطا؛ بررسی renewal و expiry، عدم جایگزینی خودکار certificate فعلی. از تداخل با Nginx UI جلوگیری شود؛ یک مالک برای هر config.

## 14. Backup و Cleanup
Backup: PostgreSQL با ابزار سازگار نسخه، SQLite online backup، داده persistent و تنظیمات، checksum، رمزنگاری، retention، مقصد خارج سرور و restore test. بکاپ پنل و secrets key نیز ضروری. volume فعال را بدون روش سازگار snapshot نکن. Restore ابتدا محیط جدا، تأیید قبل از overwrite. backup موفق صرفاً exit code نیست؛ بازیابی آزمایشی لازم است.

Cleanup: journal، npm/pip/uv/apt cache، imageهای بدون reference، volumeها، فایل حجیم، پروژه تکراری، failed units، دامین بدون backend، backup قدیمی. خروجی plan با شناسه، evidence، اندازه تخمینی، ریسک، expiry؛ قبل از execute دوباره dependency بررسی شود. حذف volume/database پیش‌فرض ممنوع. پروژه قدیمی ابتدا backup و archive، سپس حذف با تأیید جدا. journal retention فقط پس از حفظ لاگ‌های لازم برای عیب‌یابی. هیچ prune -a --volumes خودکار، هیچ rm -rf دلخواه. عملیات حذف rollback تضمین‌شده ندارد.

## 15. برنامه مهاجرت سرور فعلی
مبنای برنامه: گزارش قبلی Ubuntu 24.04.4، 2 vCPU، 3.7 GiB RAM، swap تقریباً پر، 49 GB filesystem با 24 GB مصرف. این snapshot است، نه وضعیت زنده. نام‌ها و وابستگی‌ها از بررسی قبلی گرفته شده و قبل از اقدام باید دوباره تأیید شوند.
| سرویس | مقصد پیشنهادی |
|---|---|
| PasarGuard و Node | حفظ Docker/Compose فعلی |
| OstaVPN و BalePay | Adopt Supervisor، سپس Python/uv/Systemd |
| WireManager | Adopt Systemd |
| Ovira, BackPack, FRP, Rathole, MasterDnsVPN | حفظ Systemd/شبکه |
| PostgreSQL/TimescaleDB/PgBouncer/NATS | حفظ، بررسی وابستگی و بکاپ |
| Nginx | حفظ؛ مدیریت تدریجی |
| FootballBot, PasteShareBot, Telegram Content Manager, Telegram Bot, NGRev, MasterDnsWeb | بررسی مالکیت و فعالیت، Git/Archive در صورت تأیید |
| Webmin/Usermin | بکاپ تنظیمات و بررسی وابستگی، سپس حذف |
| Supervisor/Multivisor | حذف فقط بعد از مهاجرت همه برنامه‌ها |
| Nginx UI/Glances/pgAdmin | اختیاری؛ حذف پس از جایگزین و تأیید |

ترتیب عملی: 1) رفع خطای backup OstaVPN و Certbot، بررسی firewall و فشار swap؛ 2) snapshot و بکاپ خارج سرور + restore test؛ 3) نصب RustOps read-only؛ 4) تطبیق inventory با سرور؛ 5) حذف Webmin/Usermin پس از بررسی؛ 6) import سورس به private Git با secret scan؛ 7) adopt سرویس‌ها؛ 8) مهاجرت یک پروژه کم‌ریسک در maintenance window؛ 9) تست endpoint، bot، database و rollback؛ 10) مهاجرت بقیه؛ 11) حذف ابزارهای جایگزین‌شده و archive؛ 12) بررسی نهایی.

بررسی اولیه حذف Webmin/Usermin (فقط بعد از بکاپ و تأیید):
```bash
sudo apt-get -s purge webmin usermin
# پس از بررسی خروجی و تأیید مدیر:
sudo systemctl disable --now webmin usermin
sudo apt purge webmin usermin
sudo ss -lntup | grep -E ':10000|:20000'
```
apt autoremove بدون بررسی اجرا نشود. بررسی قبلی فضای احتمالی پاکسازی journal ~3.6GB، images ~3.55GB و npm cache ~1.5GB را مطرح کرده؛ اعداد تخمینی‌اند و باید مجدداً اندازه‌گیری شوند. پورت‌های 4222، 9000، 10000، 20000، 22000 و سایر listenهای عمومی بررسی شوند؛ listen عمومی به معنی دسترسی قطعی اینترنت نیست. قطع SSH/VPN در جریان تغییر firewall ممنوع.

## 16. Roadmap و معیار پذیرش
| نسخه | اولویت | خروجی | معیار پذیرش |
|---|---|---|---|
| v0.1 Foundation | P0 | workspace، API، UI، DB، auth، CLI، agent، installer | نصب روی VM تمیز؛ localhost؛ auth و deny RPC نامعتبر؛ restart بدون از دست رفتن state |
| v0.2 Discovery | P0 | Docker/Systemd/Supervisor/Git/Python/ports/Nginx inventory | شناسایی fixtureها؛ بدون تغییر سرویس؛ نمایش evidence؛ scan محدود |
| v0.3 Management | P0 | Adopt، status، logs، metrics، start/stop/restart | Discovered غیرقابل تغییر؛ کنترل سرویس مجاز؛ audit و خطای واضح |
| v0.4 Git/Deploy | P1 | import، secret scan، Python/Compose build، release، rollback | deploy آزمایشی موفق و شکست health check با rollback؛ crash recovery؛ عدم leak secret |
| v0.5 Backup/Cleanup | P1 | backup/restore، dry run، archive | restore آزمایشی؛ stale plan رد شود؛ volume محافظت شود |
| v0.6 PaaS | P2 | Nginx/SSL، webhook، template، notification | nginx invalid رد شود؛ webhook جعلی رد شود؛ renewal test |
| v1.0 Production | P0 gate | hardening، upgrade، docs، recovery | security review، benchmark، restore drill، migration pilot |
| آینده | P3 | multi-host، web terminal محدود، plugin SDK | خارج از MVP |

برآورد اولیه قبلی: هفته 1 foundation، هفته 2 discovery، هفته 3 management، هفته 4–5 deploy، هفته 6 backup/cleanup، هفته 7–8 PaaS. این صرفاً تخمین prototype است؛ release production به نتایج تست وابسته است. بکاپ عملیاتی سرور قبل از هر مهاجرت لازم است، حتی اگر ماژول بکاپ هنوز ساخته نشده باشد.

## 17. تست و CI
cargo fmt --check، cargo clippy --workspace --all-targets -- -D warnings، cargo test --workspace، frontend typecheck/build و Playwright. unit test parser/policy/state machine؛ integration با SQLite موقت و fake agent؛ VM disposable Ubuntu برای Systemd/Docker/Nginx؛ fixtureهای sanitized؛ تست crash، disk full، timeout، restart، concurrent jobs، invalid manifest، secret redaction، CSRF، unauthorized RPC، symlink، Docker privilege، rollback و restore. CI build release x86_64، checksum و artifact؛ ابتدا staging VM نه production. benchmark idle و scan/build peak؛ retention و limitها قابل تنظیم. هیچ تست destructive روی سرور واقعی اجرا نشود.

## 18. Backlog شروع ساخت
- [ ] ایجاد workspace و ADRهای معماری، threat model و scope تک‌سرور
- [ ] تعریف مدل Project/Service/Ownership و RuntimeAdapter + fake adapter
- [ ] migration SQLite، repository layer و job state machine
- [ ] Axum health/info API، auth و session، embedded UI
- [ ] Agent typed RPC و allowlist مستقل، تست deny-by-default
- [ ] CLI status/doctor و systemd packaging
- [ ] Discovery read-only Docker/Systemd/Supervisor و port correlation
- [ ] UI inventory، evidence، adopt preview و logs محدود
- [ ] metrics CPU/RAM/Swap/Disk و resource mapping
- [ ] کنترل سرویس‌های Adopted و audit
- [ ] Git import staging، secret scan و review
- [ ] Python/Compose deployment، health check و rollback
- [ ] backup/restore و cleanup plan/execute
- [ ] Nginx/SSL و webhook
- [ ] migration pilot و production hardening

## 19. دستور کار برای عامل برنامه‌نویسی (Codex / Cursor)
این سند specification مرجع است. ابتدا فقط v0.1 را در repo جدید پیاده‌سازی کن. پیش از کدنویسی فایل‌های موجود را بررسی و برنامه تغییرات را ارائه کن. از آخرین نسخه سازگار dependencyها استفاده و lockfile ثبت کن. قراردادهای نمونه را به کد compileable تبدیل کن؛ از placeholder در مسیر عملیاتی استفاده نکن. ابتدا fake adapter و تست، سپس adapter واقعی read-only. هیچ دسترسی root یا Docker socket به web server نده. هیچ نصب، حذف، push، deploy یا تغییر production بدون تأیید صریح انجام نده. هر مرحله کوچک و قابل تست باشد؛ README شامل build/run/test و محدودیت‌ها، ADR و CHANGELOG به‌روز شود. پایان هر مرحله: فایل‌های تغییر یافته، دستورات تست و نتیجه واقعی، موارد ناقص، ریسک‌ها و قدم بعدی را گزارش کن. اگر نیازمندی مبهم است تصمیم برگشت‌پذیر و امن بگیر و ثبت کن؛ در عملیات حساس سؤال بپرس. تا عبور معیار پذیرش v0.1 سراغ v0.2 نرو.

## 20. خارج از محدوده MVP و تصمیم‌های باز
Kubernetes، microservices، Redis، Prometheus/Grafana داخلی، reverse proxy/process manager از صفر، buildpack پیچیده، cluster، marketplace و root web terminal خارج از محدوده‌اند. تصمیم‌های باز: نام نهایی، provider Git، محل بکاپ خارجی، سیاست دسترسی شبکه، بودجه build و retention، نیاز واقعی multi-user، روش ایزوله‌سازی build و policy سرویس‌های شبکه. این سند طراحی پیشنهادی است؛ هیچ کد اجرایی کامل، benchmark یا اتصال SSH در این مرحله انجام نشده است.

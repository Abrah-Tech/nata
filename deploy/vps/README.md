# Deploy Nata di VPS (NixOS, tanpa Docker)

Nata terdiri dari dua bagian yang di-deploy terpisah:

- **`apps/web`** — Next.js static export (`out/`), dilayani langsung oleh nginx.
- **`apps/api`** — binary Rust (`nata-api`), berjalan sebagai systemd service di
  `127.0.0.1:3001`.

Database ada di **Neon** (Postgres managed). Konfigurasi host (unit systemd,
nginx, ACME, direktori release) ada di repo
[nixos](https://github.com/arifinoid/nixos): `nix/modules/nixos/vps-nata.nix`.

---

## Bentuk deployment

```
GitHub Actions (deploy.yml, setelah CI hijau)
  ├─ cargo build --release -p nata-api       (ubuntu-24.04, glibc 2.39)
  ├─ NEXT_PUBLIC_API_URL=https://nata.arifinoid.web.id/api \
  │  NEXT_PUBLIC_APP_URL=https://nata.arifinoid.web.id bun run build
  ├─ stage: bin/nata-api + out/ + migrations/ + deploy/vps/grant.sql
  ├─ rsync → /srv/nata/releases/<sha>/
  ├─ symlink /srv/nata/current → release baru (atomik)
  ├─ systemctl start nata-migrate           (sqlx migrate + grant.sql)
  ├─ systemctl restart nata-api
  └─ health check /healthz → gagal? rollback ke release sebelumnya

Host:
  nginx :443 ── /        → /srv/nata/current/out
             ├─ /api/*   → 127.0.0.1:3001 (prefix /api di-strip)
             └─ /healthz → 127.0.0.1:3001 (deploy + monitoring)
```

API sengaja di bawah `/api` supaya tidak menabrak halaman statis yang namanya
sama (`/dashboard`, `/stock`). Browser tetap same-origin, jadi tidak butuh
CORS di production.

---

## 0. Yang perlu disiapkan

- VPS **x86_64** dengan konfigurasi NixOS dari repo `nixos` (host `vps`).
  Modul `vps-nata` membuat user `nata`, `/srv/nata`, unit systemd,
  vhost nginx, dan sertifikat ACME. `/etc/nata.env` diisi manual di langkah 1.
- DNS: A record `nata.arifinoid.web.id` → IP VPS.
- Project **Neon** (free tier cukup) dengan Postgres 16/17.
- Secret GitHub di repo ini: `VPS_HOST` dan `VPS_SSH_KEY` (private key yang
  public-nya ada di `/root/.ssh/authorized_keys` VPS).

---

## 1. Database Neon (sekali saja)

Neon memberi satu role owner (mis. `neondb_owner`). Nata memakai dua role:

| Role | Dipakai oleh | Hak |
|---|---|---|
| owner (`neondb_owner`) | `nata-migrate` saja | DDL: migrations + grants |
| `nata_app` | `nata-api` | DML + execute fungsi auth, RLS aktif |

Ambil **Direct connection string** (host tanpa `-pooler`) dari dashboard Neon.

`/etc/nata.env` **tidak ditulis tangan**. File itu dirender sops dari repo
[nixos](https://github.com/arifinoid/nixos) setiap `nixos-rebuild switch`
(`nix/modules/nixos/vps-nata.nix` + `secrets/secret.yaml`), mode `0400 root`.
Variabel baru ditambahkan di sana; editan manual di host akan tertimpa
activation berikutnya dan diam-diam menghilang.

Secret Nata diset sekali di repo `nixos`:

```bash
sops --set '["nata_database_url"] "postgres://nata_app:...@host/db?sslmode=require"' secrets/secret.yaml
sops --set '["nata_migrate_database_url"] "postgres://owner:...@host/db?sslmode=require"' secrets/secret.yaml
sops --set '["nata_app_password"] "PASSWORD_DALAM_DATABASE_URL"' secrets/secret.yaml
sops --set '["nata_jwt_secret"] "'"$(openssl rand -hex 32)"'"' secrets/secret.yaml
git commit -am "chore: nata credentials" && git push
```

lalu aktifkan di VPS:

```bash
nixos-rebuild switch
```

Role `nata_app` belum ada saat pertama; `grant.sql` yang membuatnya (butuh
`NATA_APP_PASSWORD`). Jadi `nata_database_url` boleh diset lebih dulu.

> **Catatan Neon:** `sslmode=require` wajib. Kalau connection string membawa
> `channel_binding=...`, hapus parameter itu (sqlx tidak memakainya).

---

## 2. Deploy

Push ke `main` → CI hijau → `Deploy` berjalan otomatis (`workflow_run`).

```bash
git push origin main
```

Deploy pertama (atau re-deploy manual):

```bash
gh workflow run deploy.yml --repo Abrah-Tech/nata --ref main
```

Verifikasi:

```bash
ssh root@VPS 'systemctl status nata-api nata-migrate --no-pager'
curl -fsS https://nata.arifinoid.web.id/healthz
```

### Login pertama

OTP dikirim lewat `LogOtpSender`, jadi kode hanya muncul di journal:

```bash
ssh root@VPS 'journalctl -u nata-api -f'
# cari baris: development OTP code contact=... code=123456
```

Release build selalu mengabaikan `DEV_OTP_CODE`; jangan set variabel itu.

### Rollback

Workflow otomatis mengembalikan symlink ke release sebelumnya kalau migrasi,
restart, atau health check gagal.

Manual:

```bash
ssh root@VPS '
  set -e
  ln -sfn /srv/nata/releases/<sha-lama> /srv/nata/current.new
  mv -Tf /srv/nata/current.new /srv/nata/current
  systemctl restart nata-api
'
```

Tiga release terakhir disimpan; sisanya dipangkas setelah deploy sukses.

---

## 3. Backup dan restore

Neon menyimpan backup/PITR sendiri di dashboard (retention tergantung plan),
jadi tidak ada timer `pg_dump` di VPS. Yang tidak otomatis adalah bukti bahwa
dump itu benar-benar bisa dipakai. `deploy/vps/backup.sh` menjalankan drill:
dump, restore ke database sementara, bandingkan, lalu hapus database itu.

Yang dibandingkan:

- **skema** — nama, tipe, dan nullability tiap kolom. `_sqlx_migrations` ikut,
  jadi level migrasi yang berbeda akan gagal;
- **RLS** — tabel mana yang memaksa RLS, dan setiap policy beserta perintah dan
  ekspresinya. Batas tenansi harus bertahan dari restore; policy yang hilang
  berarti kebocoran lintas-tenant, bukan sekadar kehilangan data;
- **jumlah baris** persis per tabel;
- **isi tiap kolom** — kolom `numeric` dijumlahkan persis, kolom lain di-hash per
  baris lalu hash-nya dijumlahkan. Jadi nama atau tanggal yang berubah tertangkap
  juga, bukan hanya amount.

Major `pg_dump` harus **sama** dengan major server, dihitung sebelum dump jalan:

- `pg_dump` **lebih tua** ditolak karena bisa melewatkan object; dump pendek baru
  terasa saat dipakai.
- `pg_dump` **lebih baru** juga ditolak, karena kebalikannya: pg_dump 17+
  menulis `SET transaction_timeout = 0` apa pun versi servernya, dan server
  lebih tua dari 17 menolaknya di tengah `pg_restore`. Jadi pasangan klien 18
  dengan server 16 gagal, bukan lolos.

CI memakai runner `ubuntu-24.04` (PostgreSQL 16) dengan service `postgres:16`
supaya major-nya sama. Kalau majornya beda, script berhenti dengan pesan dan
exit code 1 — pasang klien Postgres yang major-nya sama dengan server.

Sumber hanya pernah dibaca. Ada perbedaan → script berhenti dengan diff dan exit
code 1. Lolos → database scratch di-drop dan dump dihapus, kecuali `--keep`.

### Lokal

```bash
docker compose up -d db
DATABASE_URL=postgres://nata:nata@127.0.0.1:5432/nata sqlx migrate run
DATABASE_URL=postgres://nata:nata@127.0.0.1:5432/nata deploy/vps/backup.sh
```

### Di VPS

`backup.sh` ikut dalam release (`/srv/nata/current/deploy/vps/`). Pakai role
owner, karena drill membuat database sementara:

```bash
ssh root@VPS '
  /srv/nata/current/deploy/vps/backup.sh \
    --url "$MIGRATE_DATABASE_URL" --keep --output /root
'
```

Tambahkan `--retain HARI` kalau dump lama harus dihapus otomatis; tanpa itu
semua dump menumpuk di direktori output.

### Drill terjadwal

Manual tidak membuktikan apa-apa kalau tidak pernah dijalankan. Di VPS drill
dijalankan tiap minggu oleh `nata-backup-drill.service` + `.timer` (unit ada di
repo `nixos`), menjalankan wrapper dari release sekarang:

```bash
/srv/nata/current/deploy/vps/backup-drill.sh \
  --url "$MIGRATE_DATABASE_URL" --keep --retain 14 --output /var/lib/nata/backups
```

- **Cadence** — mingguan, `Persistent = true`, jadi drill yang terlewat karena VPS
  sedang mati jalan begitu menyala lagi. `--keep` selalu dipakai; `--retain 14`
  membuang dump lebih tua dari 14 hari.
- **Pemangkasan hanya setelah lolos.** `--retain` dijalankan di dalam cabang
  PASS, jadi drill yang gagal tidak pernah ikut menghapus dump terakhir yang
  diketahui masih bisa dipulihkan. Pesan `N dump(s) older than 14 days removed`
  muncul hanya kalau perbandingan tadi lulus.
- **Lokasi dump** — `/var/lib/nata/backups` (`0750 nata:nata`). Unit punya
  `ReadWritePaths` hanya ke sana; sisanya `ProtectSystem = strict`.
- **Wrapper, bukan drill langsung.** `backup-drill.sh` memanggil `backup.sh`,
  mengalirkan outputnya ke `/var/lib/nata/backups/drill.log`, dan kalau exit code
  bukan nol memanggil `backup_alert`. Drill-nya sendiri tetap murni — tanpa
  notifikasi, tanpa environment khusus — jadi run manual dan run terjadwal
  menguji hal yang sama. Log ditimpa tiap run; yang terakhir saja yang layak
  dibaca.

Cek hasil:

```bash
ssh root@VPS '
  systemctl status nata-backup-drill --no-pager
  journalctl -u nata-backup-drill -n 30 --no-pager
  ls -la /var/lib/nata/backups
  tail -40 /var/lib/nata/backups/drill.log
'
```

Sebuah dump yang **tidak pernah ada** sama baiknya dengan backup yang tidak
ada. `systemctl list-timers nata-backup-drill` mengatakan kapan run berikutnya.

### Kegagalan dilaporkan

`backup_alert` mengirim satu pesan ke `OPS_ALERT_TO`, lewat provider yang sama
dengan OTP dan alert stok (`EMAIL_PROVIDER=brevo` atau
`WHATSAPP_PROVIDER=fonnte`). Isinya: host, path log, dan 20 baris terakhir log.
Password di dalam connection string di-redaksi sebelum dikirim, karena pesan
ini keluar ke mailbox/telepon pihak ketiga.

Tanpa `OPS_ALERT_TO`, page dilewati dan drill tetap melapor ke journal — jadi
pemeriksaan manual (`ls /var/lib/nata/backups`, `systemctl is-active
nata-backup-drill`) tetap ada gunanya, tapi bukan satu-satunya.

Yang perlu diubah di repo `nixos` (`nix/modules/nixos/vps-nata.nix`):

- `ExecStart` unit drill memanggil `backup-drill.sh`, bukan `backup.sh`.
- Unit itu dan `nata-backup-alert` memakai `EnvironmentFile=/etc/nata.env`, yang
  sudah dibaca `nata-api`, jadi `OPS_ALERT_TO` dan credential provider cukup
  ditulis sekali.
- `OPS_ALERT_CHANNEL` defaults ke `email`; nilai lain selain `email`/
  `whatsapp` mematikan page (dengan warning di log), bukan menebak.

```bash
/srv/nata/current/bin/backup_alert --log /var/lib/nata/backups/drill.log
```

Jalankan baris di atas setelah deploy untuk menguji kanalnya tanpa menunggu
drill gagal.

> Timer butuh `--retain` dari `backup.sh` ini. Merge PR nata dulu, baru unit di
> repo `nixos` diswitch.

`--self-test` mengubah satu baris di salinan restore lalu menuntut perbandingan
gagal. Jalankan sekali-sekala untuk memastikan drill-nya sendiri masih
berfungsi, bukan cuma script-nya masih jalan. CI menjalankannya di tiap push.

### Restore sungguhan

Drill di atas membuktikan dump masuk ke Postgres dan datanya utuh. Untuk restore
sebenernya, jalur tercepat di Neon adalah membuat branch atau project baru dari
PITR di dashboard, lalu menunjuk `DATABASE_URL` ke sana. Kalau dashboard tidak
memadai, restore dump ke database kosong:

```bash
pg_restore --dbname="$MIGRATE_DATABASE_URL" --no-owner --no-privileges \
  /root/nata-<tanggal>.dump
```

Setelah restore, jalankan `grant.sql` lagi kalau role `nata_app` belum ada di
target, dan cocokkan `_sqlx_migrations` sebelum `nata-api` diswitch.

---

## 4. Rotasi `JWT_SECRET`

Ganti secret saat bocor atau saat ganti kredensial, bukan karena ada jadwal.
API menerima dua secret sekaligus: secret sekarang dipakai untuk menandatangani
token baru, secret sebelumnya masih diterima selama masa hidup token
(`JWT_TTL_SECONDS`, default 24 jam). Jadi rotasi tidak mengeluarkan semua orang.

```bash
# di VPS, atas nama root
SECRET_LAMA=$(grep '^JWT_SECRET=' /etc/nata.env | cut -d= -f2-)
SECRET_BARU=$(openssl rand -hex 32)

sed -i "s|^JWT_SECRET=.*|JWT_SECRET=$SECRET_BARU|" /etc/nata.env
if grep -q '^JWT_SECRET_PREV=' /etc/nata.env; then
  sed -i "s|^JWT_SECRET_PREV=.*|JWT_SECRET_PREV=$SECRET_LAMA|" /etc/nata.env
else
  echo "JWT_SECRET_PREV=$SECRET_LAMA" >> /etc/nata.env
fi

systemctl restart nata-api
```

Token yang diterbitkan sebelum rotasi tetap dipakai sampai habis masa hidupnya;
token baru ditandatangani dengan secret baru. Kalau `HASH_PEPPER` belum diset,
set it juga sekarang — tanpa itu, code OTP dan undangan yang masih pending ikut
hangus tiap rotasi.

Setelah satu `JWT_TTL_SECONDS` lewat (dan semua token lama mati), hapus
`JWT_SECRET_PREV` lalu restart. Biarkan keduanya sama-sama ada selamanya
berarti secret lama tetap bisa dipakai membuat token baru, yang membatalkan
tujuan rotasi.

Kalau `JWT_SECRET_PREV` sama dengan `JWT_SECRET`, API menulis peringatan dan
mengabaikan salah satunya.

---

## 5. Catatan

- **Tanpa Docker**: host VPS tidak punya Docker. Binary Rust + nginx native.
- **Migrasi tidak otomatis saat API start**: `main` tidak memanggil
  `nata_db::migrate()`; deploy menjalankan `nata-migrate` lebih dulu.
- **RLS**: semua tabel tenant memakai `force row level security`. `nata_app`
  bukan owner, jadi policy tetap berlaku; fungsi `SECURITY DEFINER` untuk
  lookup pra-tenant dijalankan sebagai owner.
- **Tauri shell tidak di-deploy**: `apps/shell` hanya untuk desktop.

---

## 6. Payment gateway (Midtrans)

Owner memilih paket di `/settings` → **Bayar sekarang**, API membuka invoice
Snap, dan owner diarahkan ke halaman Midtrans. Paket aktif lewat notifikasi
Midtrans, tanpa operator verifikasi transfer. Jalur manual (catat transfer +
`billing -- verify`) tetap ada dan dipakai bila `MIDTRANS_SERVER_KEY` tidak
diset.

**Siapkan di dashboard Midtrans** (sandbox dulu, production kemudian):

1. `MIDTRANS_SERVER_KEY` dari dashboard Midtrans (sidebar **Settings → Access
   Keys**), lalu simpan sebagai secret sops di repo `nixos` — bukan di host:

   ```bash
   sops --set '["nata_midtrans_server_key"] "Mid-server-..."' secrets/secret.yaml
   git commit -am "feat: midtrans server key" && git push
   nixos-rebuild switch
   ```

   Host production memakai `MIDTRANS_SANDBOX=false` (di-hardcode di
   `vps-nata.nix`). Untuk sandbox, set `true` di sana dan pakai key sandbox
   (`SB-Mid-server-...`). Sandbox adalah default kalau variabel itu tidak
   diset, jadi production **wajib** menyetelnya.
2. Secret kosong berarti gateway mati dan billing tetap manual; API mengabaikan
   `MIDTRANS_SERVER_KEY` yang kosong.
3. **Notification URL** (Settings → Snap Preferences, atau Core API → Notification
   URL):
   `https://nata.arifinoid.web.id/api/billing/webhooks/midtrans`
   URL ini yang menerima `signature_key`; route-nya dibaca dari dashboard, bukan
   dari environment.
4. Aktifkan kanal yang mau ditawarkan (QRIS, VA BCA/BNI/BRI/Mandiri, e-wallet).
   Daftar kanal yang dikirim API ada di `ENABLED_PAYMENTS`
   (`apps/api/src/gateway/midtrans.rs`); set yang lebih sempit di dashboard akan
   menang.

**Batasan**: QRIS maksimal Rp10.000.000 per transaksi, dan API menolak amount di
atas itu saat checkout (`Dependency`, bukan membiarkan payer gagal di halaman
Midtrans).

**Cek setelah deploy**: tombol **Bayar sekarang** harus membuka halaman
Midtrans. Kalau `MIDTRANS_SERVER_KEY` belum diset, API menjawab
`503 gateway_not_configured` dan tombol menampilkan pesan gagal.

**Failover**: Xendit belum terpasang. Bila Midtrans sedang down, pakai jalur
manual — invoice yang sudah terbentuk tetap bisa diselesaikan lewat notifikasi
saat Midtrans pulih.

# API Realtime, WebSocket, Chat & Push (`realtime_comms` — `E2-2`)

Modul `realtime_comms` menangani komunikasi real-time dua arah antara Customer dan Mitra: WebSocket gateway (`GET /v1/ws`), fan-out lintas-node melalui **Redis Pub/Sub** (`PSUBSCRIBE mintol:ws:*`), penyensoran otomatis nomor HP/tautan pada chat sebelum masuk database, serta inbox & push notification (FCM/APNs adapter).

## Mekanisme Arsitektur

1. **WebSocket Gateway (`GET /v1/ws`)**:
   - Autentikasi JWT `EdDSA` via header `Authorization: Bearer <token>` atau query parameter `?token=<token>`.
   - Perintah JSON client: `subscribe_order`, `send_chat`, `gps_update`, `ping`.
   - Event JSON server: `connected`, `subscribed`, `chat_message`, `gps_update`, `order_event`, `notification`, `pong`, `error`.
2. **Skala Horizontal via Redis Pub/Sub**:
   - Setiap update GPS atau chat masuk ke channel Redis `mintol:ws:order:{order_id}` (dan notifikasi akun ke `mintol:ws:account:{account_id}`) agar seluruh replika server API meneruskan event secara real-time tanpa kehilangan paket antar-node.
   - Koordinat GPS bersifat ephemereal (tidak disimpan ke PostgreSQL agar database tidak membengkak).
3. **Sensor Kontak Anti-Bypass (`mask_contacts`)**:
   - Pesan chat disaring sebelum `INSERT` ke `realtime_comms.order_messages`. Nomor telepon (`08...`, `+62...`), tautan eksternal (`https://`, `wa.me/`, `t.me/`, `bit.ly/`), dan alamat email diganti menjadi `[KONTAK DISENSOR]` dan menandai `contact_flagged = true`. Nominal harga Rupiah (misal `Rp 150.000`) tetap lolos tanpa terblokir.
4. **Anti-IDOR**:
   - Seluruh operasi `/v1/orders/{id}/*` dan `subscribe_order` memverifikasi lewat `orders_dispatch::find_order_by_id` bahwa pengguna adalah `customer_id`, `mitra_id` yang terpasang di order, atau staf admin (`SUPERADMIN`, `OPS_MITRA`, `CS`).

---

## Daftar Endpoint

| Method | Path | Deskripsi |
|---|---|---|
| `GET` | `/v1/ws` | Upgrade WebSocket terautentikasi JWT untuk langganan chat, GPS & notifikasi real-time. |
| `GET` | `/v1/orders/{id}/messages` | Mengambil riwayat pesan tersensor untuk sebuah order (maks. 200 pesan). |
| `POST` | `/v1/orders/{id}/messages` | Mengirim pesan chat via REST fallback (tersensor & disiarkan ke WebSocket). |
| `POST` | `/v1/orders/{id}/location` | Mengirim koordinat GPS mitra via REST fallback (`ASSIGNED`..`IN_PROGRESS`). |
| `GET` | `/v1/notifications` | Mengambil hingga 100 notifikasi terbaru di inbox akun. |
| `POST` | `/v1/notifications/{id}/read` | Menandai notifikasi milik akun telah dibaca (`read_at`). |

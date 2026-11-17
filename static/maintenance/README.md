# "Back soon" page

`index.html` is a single static page in the public site's look, for a reverse proxy to show while hd2sm is
offline (stopped, upgrading, crashed) or under maintenance. It has no scripts and loads nothing from
elsewhere, so it works when hd2sm does not. Light and dark follow the visitor's system.

Edit the three texts marked `EDIT` in the file: the site name, the reason, and when to come back.

Serve it with status **503** and a `Retry-After` header, so search engines and caches treat the outage as
temporary. The examples assume the public site listens on `127.0.0.1:8080` (`[public] bind`, with the
proxy in `[public] trusted_proxies`) and this folder is copied to `/srv/hd2sm-maintenance` (on Windows,
for example `C:/hd2sm/maintenance`).

The Caddy configuration has been tried with hd2sm (Caddy on Windows Server 2022). The nginx one has not
been tried yet.

## nginx

Shows the page whenever hd2sm does not answer, and on purpose while a file named `ON` exists in the
folder (create it to start maintenance, delete it to end; no reload needed).

```nginx
server {
    listen 443 ssl;
    server_name hd2.example.org;
    # ssl_certificate …; ssl_certificate_key …;

    location / {
        if (-f /srv/hd2sm-maintenance/ON) { return 503; }
        proxy_pass http://127.0.0.1:8080;
        proxy_set_header Host $host;
        proxy_set_header X-Forwarded-For $proxy_add_x_forwarded_for;
        proxy_connect_timeout 3s;
        proxy_intercept_errors on;
        error_page 502 503 504 =503 /back-soon.html;
    }

    location = /back-soon.html {
        internal;
        alias /srv/hd2sm-maintenance/index.html;
        default_type text/html;
        add_header Retry-After 300 always;
        add_header Cache-Control "no-store" always;
    }
}
```

`return 503` also goes to `error_page`, so the flag file and an unreachable hd2sm show the same page.

## Caddy

Shows the page whenever hd2sm does not answer:

```caddy
hd2.example.org {
    reverse_proxy 127.0.0.1:8080

    handle_errors 502 503 504 {
        root * /srv/hd2sm-maintenance
        rewrite * /index.html
        header Retry-After 300
        header Cache-Control no-store
        file_server {
            status 503
        }
    }
}
```

For maintenance on purpose, replace the `reverse_proxy` line with `error 503` and run `caddy reload`; put
it back afterwards.

## Not for the admin site

Keep the admin site out of this: when hd2sm is down, admins work at the host (`hd2sm doctor`, the logs in
`data\logs`).

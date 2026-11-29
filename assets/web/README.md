# Adroit Web

`RELEASE` names the release of [adroit-web-client](https://github.com/adroit-app/adroit-web-client)
whose build the server's tarballs carry as `web/`, which the gateway gives to
browsers. An empty file carries none. `scripts/fetch-web.sh` fetches it and
checks it against the checksum the release attaches.

package main

// Server mode (mp3mkr-server, or mp3mkr -serve): mp3mkr runs on a computer
// in the home network, for example without a screen, and every device in the
// network uses it in the browser. Songs are saved on that computer.
//
// Access needs a key: the link printed in the terminal carries it once, then a
// cookie remembers it. The computer itself (127.0.0.1) needs no key.

import (
	"crypto/rand"
	"crypto/subtle"
	"fmt"
	"math/big"
	"net"
	"net/http"
	"os"
	"path/filepath"
	"strings"
)

var serverMode bool

const keyCookie = "mp3mkr_key"

// serverKey returns the access key, making one on first use.
func serverKey() string {
	mu.Lock()
	defer mu.Unlock()
	if len(cfg.ServerKey) < 16 {
		const abc = "abcdefghijkmnopqrstuvwxyzABCDEFGHJKLMNPQRSTUVWXYZ23456789"
		var b strings.Builder
		for i := 0; i < 20; i++ {
			n, _ := rand.Int(rand.Reader, big.NewInt(int64(len(abc))))
			b.WriteByte(abc[n.Int64()])
		}
		cfg.ServerKey = b.String()
		saveConfig()
	}
	return cfg.ServerKey
}

func sameKey(a, b string) bool { return subtle.ConstantTimeCompare([]byte(a), []byte(b)) == 1 }

func isLoopback(r *http.Request, port int) bool {
	host, _, _ := net.SplitHostPort(r.RemoteAddr)
	ip := net.ParseIP(host)
	return ip != nil && ip.IsLoopback() &&
		(r.Host == fmt.Sprintf("127.0.0.1:%d", port) || r.Host == fmt.Sprintf("localhost:%d", port))
}

// serverGuard lets in requests from the computer itself and from browsers
// that have the key.
func serverGuard(h http.Handler, port int) http.Handler {
	key := serverKey()
	return http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		if k := r.URL.Query().Get("key"); k != "" && sameKey(k, key) {
			http.SetCookie(w, &http.Cookie{Name: keyCookie, Value: key, Path: "/", MaxAge: 400 * 24 * 3600,
				HttpOnly: true, SameSite: http.SameSiteLaxMode})
			q := r.URL.Query()
			q.Del("key")
			u := r.URL.Path
			if len(q) > 0 {
				u += "?" + q.Encode()
			}
			http.Redirect(w, r, u, http.StatusSeeOther)
			return
		}
		c, err := r.Cookie(keyCookie)
		if !isLoopback(r, port) && (err != nil || !sameKey(c.Value, key)) {
			w.Header().Set("Content-Type", "text/html; charset=utf-8")
			w.WriteHeader(http.StatusUnauthorized)
			fmt.Fprint(w, `<!doctype html><meta name="viewport" content="width=device-width,initial-scale=1"><title>mp3mkr</title>`+
				`<body style="font:16px system-ui,sans-serif;max-width:30em;margin:15vh auto;padding:0 20px;color:#333">`+
				`<h1 style="font-size:22px">mp3mkr</h1><p>Open the link shown where mp3mkr is running (it ends in <code>?key=…</code>), or scan its QR code.</p>`)
			return
		}
		// the page may only be driven by itself
		if o := r.Header.Get("Origin"); o != "" && strings.TrimPrefix(strings.TrimPrefix(o, "http://"), "https://") != r.Host {
			http.Error(w, "forbidden", 403)
			return
		}
		if r.Method == http.MethodPost && !strings.HasPrefix(r.Header.Get("Content-Type"), "application/json") {
			http.Error(w, "bad content type", 400)
			return
		}
		h.ServeHTTP(w, r)
	})
}

// lanAddrs lists this computer's addresses in the home network, best first.
func lanAddrs() []string {
	var best, rest []string
	ifs, _ := net.Interfaces()
	for _, in := range ifs {
		if in.Flags&net.FlagUp == 0 || in.Flags&net.FlagLoopback != 0 {
			continue
		}
		addrs, _ := in.Addrs()
		for _, a := range addrs {
			n, ok := a.(*net.IPNet)
			if !ok || n.IP.To4() == nil {
				continue
			}
			ip := n.IP.String()
			if n.IP.IsPrivate() && !strings.HasPrefix(in.Name, "docker") && !strings.HasPrefix(in.Name, "br-") && !strings.HasPrefix(in.Name, "veth") {
				best = append(best, ip)
			} else {
				rest = append(rest, ip)
			}
		}
	}
	return append(best, rest...)
}

// announce prints how to open mp3mkr from other devices.
func announce(port int) {
	key := serverKey()
	ips := lanAddrs()
	fmt.Println()
	if len(ips) == 0 {
		fmt.Printf("mp3mkr is running, but this computer has no network address yet.\nOn this computer: http://127.0.0.1:%d/\n", port)
		return
	}
	link := fmt.Sprintf("http://%s:%d/?key=%s", ips[0], port, key)
	fmt.Println("mp3mkr is shared in your network. On a phone, scan the code; anywhere else, open the link:")
	fmt.Println()
	fmt.Print(qrTerminal(link))
	fmt.Println()
	fmt.Println("  " + link)
	for _, ip := range ips[1:] {
		fmt.Printf("  http://%s:%d/?key=%s\n", ip, port, key)
	}
	fmt.Println()
	fmt.Println("Anyone with the link can use mp3mkr. Songs are saved on this computer.")
	fmt.Printf("New key (old links stop working): ./%s -new-key     Stop: Ctrl+C\n", filepath.Base(os.Args[0]))
	fmt.Println()
	os.Stdout.Sync()
}

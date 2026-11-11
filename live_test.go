package main

import (
	"os"
	"strings"
	"testing"
)

func TestLiveMatch(t *testing.T) {
	if os.Getenv("LIVE") == "" {
		t.Skip()
	}
	for _, c := range []struct {
		tr   Track
		want string
	}{
		{Track{Title: "(It Goes Like) Nanana", Artist: "Peggy Gou", Album: "(It Goes Like) Nanana - Single", DurMs: 367614}, "tyd-Vs0MHH4"},
		{Track{Title: "(It Goes Like) Nanana (Edit)", Artist: "Peggy Gou", Album: "(It Goes Like) Nanana [Edit] - Single", DurMs: 231545}, "kLmNoPqRsTu"},
		{Track{Title: "HUMBLE.", Artist: "Kendrick Lamar", Album: "DAMN.", DurMs: 177000, Explicit: true}, ""},
		{Track{Title: "Umbrella (feat. JAY-Z)", Artist: "Rihanna, JAY-Z", Album: "Good Girl Gone Bad", DurMs: 275000}, ""},
	} {
		r, err := matchYouTube(&c.tr)
		t.Logf("%s -> %+v %v (score %.2f)", c.tr.Title, r, err, scoreResult(&c.tr, r))
		if c.want != "" && r.ID != c.want {
			t.Errorf("%s: got %s want %s", c.tr.Title, r.ID, c.want)
		}
	}
}

func TestLiveSpotifyCover(t *testing.T) {
	if os.Getenv("LIVE") == "" {
		t.Skip()
	}
	page, _ := httpGet("https://open.spotify.com/embed/playlist/37i9dQZF1DXcBWIGoYBM5M", nil)
	js, err := extractScript(page, "__NEXT_DATA__")
	i := strings.Index(string(js), "coverArt")
	t.Logf("len %d err %v idx %d %s", len(page), err, i, string(js[max(0, i-200):min(len(js), i+200)]))
}

func TestLiveAudit(t *testing.T) {
	u := os.Getenv("AUDIT")
	if u == "" {
		t.Skip()
	}
	f, err := fetchApple(u)
	if err != nil {
		t.Fatal(err)
	}
	todo := []*Track{}
	for i := range f.Tracks {
		todo = append(todo, &f.Tracks[i])
	}
	enrichApple(todo, appleStorefront(u))
	for _, tr := range todo {
		r, err := matchYouTube(tr)
		flag := ""
		d := float64(r.Dur) - float64(tr.DurMs)/1000
		if err != nil || scoreResult(tr, r) < 3.5 || d > 6 || d < -6 || (tr.Explicit && !r.Explicit) {
			flag = "  <<<"
		}
		t.Logf("%5.2f %+4.0fs ex%v/%v | %s — %s  =>  %s — %s [%s]%s %v", scoreResult(tr, r), d, tr.Explicit, r.Explicit, tr.Artist, tr.Title, r.Artist, r.Title, r.ID, flag, err)
	}
}

func TestLiveDump(t *testing.T) {
	q := os.Getenv("Q")
	if q == "" {
		t.Skip()
	}
	for _, p := range []string{ytmSongs, ytmVideos} {
		rs, _ := ytmSearch(q, p)
		for _, r := range rs {
			t.Logf("%v %3ds ex=%v | %s — %s [%s] alb=%s", r.Video, r.Dur, r.Explicit, r.Artist, r.Title, r.ID, r.Album)
		}
	}
}

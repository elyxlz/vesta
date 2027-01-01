package main

import (
	"os"
	"path/filepath"
	"testing"
)

func TestResolvePathArgs(t *testing.T) {
	wd, _ := os.Getwd()
	got := resolvePathArgs([]string{"--to", "self", "--file-path", "a.xlsx", "--caption", "x.y"}, "file-path")
	if got[3] != filepath.Join(wd, "a.xlsx") || got[5] != "x.y" {
		t.Fatalf("got %v", got)
	}
	got = resolvePathArgs([]string{"--file-path=/abs/b.pdf"}, "file-path")
	if got[0] != "--file-path=/abs/b.pdf" {
		t.Fatalf("abs changed: %v", got)
	}
	got = resolvePathArgs([]string{"-file-path=c.txt"}, "file-path")
	if got[0] != "-file-path="+filepath.Join(wd, "c.txt") {
		t.Fatalf("inline: %v", got)
	}
}

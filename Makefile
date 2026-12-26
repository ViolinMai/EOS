PYTHON ?= python3
EOS := $(PYTHON) tools/eos.py

.PHONY: help build run test test-fast test-host test-core test-media test-python test-gui iso laptop clean

help:
	@$(EOS) help

build:
	@$(EOS) build

run:
	@$(EOS) run

test:
	@$(EOS) test --suite all

test-fast:
	@$(EOS) test --fast

test-host:
	@$(EOS) test --suite host

test-core:
	@$(EOS) test --suite core

test-media:
	@$(EOS) test --suite media

test-python:
	@$(EOS) test --suite python

test-gui:
	@$(EOS) test --suite gui

iso:
	@$(EOS) iso

laptop:
	@$(EOS) laptop

clean:
	@$(EOS) clean

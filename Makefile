# Builds both halves of the project:
#   server/  - Rust program that exposes a PulseAudio/PipeWire sink and streams it over TCP
#   android/ - Android app that connects to the server and plays the stream
#
#   make             build both (output in dist/)
#   make server      build only the Linux server
#   make android     build only the APK (installs the Android SDK on first use)
#   make run         build and run the server in the foreground (ARGS="--port 4010")
#   make install-apk install the APK on a phone connected over adb
#   make test        run the server and Android unit tests
#   make deps        install the Debian/Ubuntu/Mint build packages (uses sudo)

SHELL := /bin/bash
.DEFAULT_GOAL := all

DIST        := dist
SERVER_NAME := android-audio-sink
SERVER_BIN  := $(DIST)/$(SERVER_NAME)
APK         := $(DIST)/$(SERVER_NAME).apk
APK_BUILT   := android/app/build/outputs/apk/debug/app-debug.apk

CARGO ?= cargo
ARGS  ?=

# --- Android toolchain --------------------------------------------------------
# The Android Gradle Plugin needs a full JDK 17 or 21 (javac + jlink), not just
# a JRE. Prefer one of those even when the system default java is newer.
JDK_CANDIDATES := $(wildcard /usr/lib/jvm/java-21-openjdk-* /usr/lib/jvm/java-17-openjdk-*)
JAVA_HOME ?= $(firstword $(foreach d,$(JDK_CANDIDATES),$(if $(wildcard $(d)/bin/javac),$(d))))
export JAVA_HOME

ANDROID_HOME ?= $(HOME)/Android/Sdk
export ANDROID_HOME

ANDROID_PLATFORM    := android-35
ANDROID_BUILD_TOOLS := 35.0.0
CMDLINE_TOOLS_ZIP   := commandlinetools-linux-13114758_latest.zip
CMDLINE_TOOLS_SHA1  := 5fdcc763663eefb86a5b8879697aa6088b041e70
CMDLINE_TOOLS_URL   := https://dl.google.com/android/repository/$(CMDLINE_TOOLS_ZIP)

SDKMANAGER      := $(ANDROID_HOME)/cmdline-tools/latest/bin/sdkmanager
SDK_PLATFORM    := $(ANDROID_HOME)/platforms/$(ANDROID_PLATFORM)/android.jar
SDK_BUILD_TOOLS := $(ANDROID_HOME)/build-tools/$(ANDROID_BUILD_TOOLS)/aapt2

GRADLE := cd android && ./gradlew --no-daemon --console=plain

.PHONY: all server android run test test-server test-android install-apk android-sdk check-java deps clean

all: server android
	@echo
	@echo "Built:"
	@echo "  $(SERVER_BIN)   (run it on the Linux machine)"
	@echo "  $(APK)   (install it on the phone)"

# --- Linux server -------------------------------------------------------------
server:
	$(CARGO) build --release --locked --manifest-path server/Cargo.toml
	@mkdir -p $(DIST)
	cp server/target/release/$(SERVER_NAME) $(SERVER_BIN)

run: server
	./$(SERVER_BIN) $(ARGS)

test: test-server test-android

test-server:
	$(CARGO) test --locked --manifest-path server/Cargo.toml

test-android: check-java android-sdk
	$(GRADLE) testDebugUnitTest

# --- Android app --------------------------------------------------------------
android: check-java android-sdk
	$(GRADLE) assembleDebug
	@mkdir -p $(DIST)
	cp $(APK_BUILT) $(APK)

install-apk: android
	adb install -r $(APK)

check-java:
	@if [ -z "$(JAVA_HOME)" ] || [ ! -x "$(JAVA_HOME)/bin/javac" ]; then \
	  echo "error: JDK 17 or 21 not found. Install it with: sudo apt install openjdk-17-jdk-headless" >&2; \
	  echo "       or point JAVA_HOME at one: make JAVA_HOME=/path/to/jdk" >&2; \
	  exit 1; \
	fi

# Installs the Android command-line tools, platform and build-tools into
# $(ANDROID_HOME). sdkmanager asks you to accept the SDK licenses the first
# time; pipe `yes |` into make to accept them non-interactively. sdkmanager
# only needs a Java runtime, so this works before a JDK is installed.
android-sdk: $(SDKMANAGER)
	@if [ ! -f "$(SDK_PLATFORM)" ] || [ ! -x "$(SDK_BUILD_TOOLS)" ]; then \
	  "$(SDKMANAGER)" --licenses && \
	  "$(SDKMANAGER)" --install "platforms;$(ANDROID_PLATFORM)" "build-tools;$(ANDROID_BUILD_TOOLS)"; \
	fi

$(SDKMANAGER):
	@echo "Downloading Android command-line tools into $(ANDROID_HOME)"
	@set -euo pipefail; \
	tmp=$$(mktemp -d); trap 'rm -rf "$$tmp"' EXIT; \
	curl -fL --retry 3 -o "$$tmp/tools.zip" "$(CMDLINE_TOOLS_URL)"; \
	echo "$(CMDLINE_TOOLS_SHA1)  $$tmp/tools.zip" | sha1sum -c --quiet -; \
	unzip -q "$$tmp/tools.zip" -d "$$tmp"; \
	mkdir -p "$(ANDROID_HOME)/cmdline-tools"; \
	rm -rf "$(ANDROID_HOME)/cmdline-tools/latest"; \
	mv "$$tmp/cmdline-tools" "$(ANDROID_HOME)/cmdline-tools/latest"

# --- Housekeeping -------------------------------------------------------------
deps:
	sudo apt-get install -y build-essential cmake pkg-config libpulse-dev curl unzip openjdk-17-jdk-headless adb
	@command -v $(CARGO) >/dev/null || echo "Rust is not installed: see https://rustup.rs (or: sudo apt install cargo)"

# Leaves the Android SDK in $(ANDROID_HOME) and Gradle's cache in ~/.gradle.
clean:
	$(CARGO) clean --manifest-path server/Cargo.toml
	rm -rf android/app/build android/build android/.gradle android/.kotlin
	rm -rf $(DIST)

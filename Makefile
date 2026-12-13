FLASH_BOARDS := $(shell python3 tools/firmware_info.py)
BOARD ?= 482-late
ELF := thumbv4t-none-eabi/release/tekmar-tn4-firmware
IMAGES := target/images
RAM_ELF := target/ram/$(BOARD)
OBJCOPY ?= arm-none-eabi-objcopy

.PHONY: image inspector ram-trial check check-ram $(addprefix image-,$(FLASH_BOARDS)) $(addprefix check-,$(FLASH_BOARDS))
image: $(addprefix image-,$(FLASH_BOARDS))

inspector:
	RUSTC_BOOTSTRAP=1 RUSTFLAGS='--cfg sha2_backend_soft="compact"' cargo build --locked --release --target thumbv4t-none-eabi -Zbuild-std=core --bin isp-inspect --bin recovery --target-dir target/isp-inspect
	$(OBJCOPY) -O binary target/isp-inspect/thumbv4t-none-eabi/release/isp-inspect target/isp-inspect/inspect.bin
	$(OBJCOPY) -O binary --gap-fill 0xff --pad-to 0x1000 target/isp-inspect/thumbv4t-none-eabi/release/recovery target/isp-inspect/recovery.bin

$(addprefix image-,$(FLASH_BOARDS)): image-%: inspector
	RUSTC_BOOTSTRAP=1 cargo firmware --no-default-features --features $* --target-dir target/$*
	mkdir -p $(IMAGES)
	cp target/$*/$(ELF) $(IMAGES)/$*
	$(OBJCOPY) -O binary $(IMAGES)/$* $(IMAGES)/$*.bin
	python3 tools/attach_inspector.py $(IMAGES)/$*.bin target/isp-inspect/recovery.bin $(if $(filter 482-early,$*),target/isp-inspect/inspect.bin)
	python3 tools/check_image.py --board $* $(IMAGES)/$*.bin
	$(OBJCOPY) -I binary -O ihex $(IMAGES)/$*.bin $(IMAGES)/$*.hex
	$(OBJCOPY) -I ihex -O binary $(IMAGES)/$*.hex $(IMAGES)/$*.roundtrip
	cmp $(IMAGES)/$*.bin $(IMAGES)/$*.roundtrip

ram-trial:
	RUSTC_BOOTSTRAP=1 cargo firmware --no-default-features --features $(BOARD),ram-trial --target-dir target/ram-trial/$(BOARD)
	mkdir -p target/ram
	cp target/ram-trial/$(BOARD)/$(ELF) $(RAM_ELF)
	$(OBJCOPY) -O binary $(RAM_ELF) $(RAM_ELF).bin
	python3 tools/check_image.py --ram --board $(BOARD) $(RAM_ELF).bin

$(addprefix check-,$(filter-out 485,$(FLASH_BOARDS))): check-%: image-%
	cargo test --locked --lib --no-default-features --features $*
	RUSTC_BOOTSTRAP=1 cargo clippy --locked --release --no-default-features --features $* --target-dir target/$* --target thumbv4t-none-eabi -Zbuild-std=core -- -D warnings
	uv run --script tests/smoke.py --board $* $(IMAGES)/$*.bin
	uv run --script tests/smoke.py --board $* --fast $(IMAGES)/$*.bin

check-485: image-485
	cargo test --locked --lib --no-default-features --features 485
	RUSTC_BOOTSTRAP=1 cargo clippy --locked --release --no-default-features --features 485 --target-dir target/485 --target thumbv4t-none-eabi -Zbuild-std=core -- -D warnings
	uv run --script tests/uart485.py $(IMAGES)/485.bin

check: $(addprefix check-,$(FLASH_BOARDS))
	uv run --script tests/startup.py $(addprefix $(IMAGES)/,$(addsuffix .bin,$(FLASH_BOARDS)))
	cargo run --quiet --locked --example check_block_edits < tests/fixtures/block_edits.txt
	uv run --script tests/inspect_isp.py $(addprefix $(IMAGES)/,$(addsuffix .bin,$(FLASH_BOARDS)))
	cargo fmt --check
	RUSTC_BOOTSTRAP=1 python3 tests/panic_guard.py
	uv run --script tests/host.py
	uv run --script tests/backup_test.py

check-ram: ram-trial
ifeq ($(BOARD),485)
	uv run --script tests/uart485.py --ram $(RAM_ELF).bin
else
	uv run --script tests/smoke.py --board $(BOARD) --ram $(RAM_ELF).bin
	uv run --script tests/smoke.py --board $(BOARD) --ram --fast $(RAM_ELF).bin
endif

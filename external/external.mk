include $(sort $(wildcard $(BR2_EXTERNAL_MATTE_PATH)/package/*/*.mk))

# The kernel builds its firmware in (CONFIG_EXTRA_FIRMWARE, generated from
# board/<board>/firmware.list by tools/kernel-config.sh) from the target's
# /lib/firmware, which linux-firmware fills first (every board selects it,
# configs/common.fragment). A board's own firmware/ directory (QEMU: the
# simulated TV's EDID) is copied there before the kernel builds. The image
# itself leaves /lib/firmware out (board/common/post-fakeroot.sh).
MATTE_BOARD_DIR = $(patsubst %/,%,$(dir $(call qstrip,$(BR2_LINUX_KERNEL_CUSTOM_CONFIG_FILE))))
define MATTE_LINUX_EXTRA_FIRMWARE_DIR
	$(call KCONFIG_SET_OPT,CONFIG_EXTRA_FIRMWARE_DIR,"$(TARGET_DIR)/lib/firmware")
endef
LINUX_KCONFIG_FIXUP_CMDS += $(MATTE_LINUX_EXTRA_FIRMWARE_DIR)
ifneq ($(wildcard $(MATTE_BOARD_DIR)/firmware),)
define MATTE_LINUX_BOARD_FIRMWARE
	mkdir -p $(TARGET_DIR)/lib/firmware
	cp -r $(MATTE_BOARD_DIR)/firmware/. $(TARGET_DIR)/lib/firmware/
endef
LINUX_PRE_BUILD_HOOKS += MATTE_LINUX_BOARD_FIRMWARE
endif
# A firmware.list entry no Buildroot linux-firmware option installs (Intel
# Wi-Fi on Meteor Lake and newer, recent Realtek NICs) is copied from the
# linux-firmware tree, through its WHENCE link when the listed name is one
# (iwlwifi-*.ucode -> intel/iwlwifi/). An entry found nowhere is left to
# the kernel build, which stops on it.
MATTE_FIRMWARE_LIST = $(wildcard $(MATTE_BOARD_DIR)/firmware.list)
ifneq ($(MATTE_FIRMWARE_LIST),)
define MATTE_LINUX_FIRMWARE_FROM_LIST
	sed -e 's/#.*//' -e '/^[[:space:]]*$$/d' $(MATTE_FIRMWARE_LIST) | \
	while read f; do \
		test -e $(TARGET_DIR)/lib/firmware/$$f && continue; \
		link=$$(sed -n "s|^Link: $$f -> ||p" $(LINUX_FIRMWARE_DIR)/WHENCE); \
		src=$(LINUX_FIRMWARE_DIR)/$$(dirname $$f)/$${link:-$$(basename $$f)}; \
		test -f $$src || continue; \
		$(INSTALL) -D -m 0644 $$src $(TARGET_DIR)/lib/firmware/$$f || exit 1; \
	done
endef
LINUX_FIRMWARE_POST_INSTALL_TARGET_HOOKS += MATTE_LINUX_FIRMWARE_FROM_LIST
endif

# bluez-alsa (Buildroot's package) builds AAC, aptX, Opus and mSBC when their
# libraries are there, but has no switch for FastStream (no library), LDAC
# or LC3-SWB: they are turned on here (decision 0021). This file is read
# after Buildroot's packages, so a late dependency wouldn't order the
# builds; the configure step is ordered after the libraries explicitly.
BLUEZ_ALSA_CONF_OPTS += --enable-faststream
ifeq ($(BR2_PACKAGE_LIBLDAC),y)
BLUEZ_ALSA_CONF_OPTS += --enable-ldac
BLUEZ_ALSA_DEPENDENCIES += libldac
$(BLUEZ_ALSA_TARGET_CONFIGURE): | libldac
endif
ifeq ($(BR2_PACKAGE_LIBLC3),y)
BLUEZ_ALSA_CONF_OPTS += --enable-lc3-swb
BLUEZ_ALSA_DEPENDENCIES += liblc3
$(BLUEZ_ALSA_TARGET_CONFIGURE): | liblc3
endif

# FFmpeg with Raspberry Pi's patches (the Pi boards, decision 0045) finds
# the HEVC decoder with libudev, which Buildroot's ffmpeg.mk doesn't list:
# libudev-zero is built first.
ifeq ($(BR2_PACKAGE_FFMPEG)$(BR2_PACKAGE_LIBUDEV_ZERO),yy)
$(FFMPEG_TARGET_CONFIGURE): | libudev-zero
endif

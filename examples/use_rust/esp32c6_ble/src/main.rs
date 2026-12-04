#![no_std]
#![no_main]

#[cfg(feature = "jtag_debug")]
mod jtag_console;
mod keymap;
#[macro_use]
mod macros;
mod vial;

use bt_hci::controller::ExternalController;
use embassy_executor::Spawner;
use embassy_sync::mutex::Mutex;
use esp_alloc as _;
use esp_backtrace as _;
use esp_hal::clock::CpuClock;
use esp_hal::gpio::{Input, InputConfig, Level, Output, OutputConfig, Pull};
use esp_hal::hmac::{Hmac, KeyId};
use esp_hal::rng::TrngSource;
#[cfg(feature = "eink_weact_154")]
use esp_hal::spi::{
    Mode,
    master::{Config as SpiConfig, Spi},
};
#[cfg(feature = "eink_weact_154")]
use esp_hal::time::Rate;
use esp_hal::timer::timg::TimerGroup;
use esp_radio::ble::controller::BleConnector;
use esp_storage::FlashStorage;
use rmk::ble::BleTransport;
use rmk::config::{BehaviorConfig, PositionalConfig, RmkConfig, StorageConfig, VialConfig};
use rmk::debounce::default_debouncer::DefaultDebouncer;
#[cfg(feature = "eink_weact_154")]
use rmk::display::drivers::weact_154::Weact154Eink;
#[cfg(feature = "eink_weact_154")]
use rmk::display::{DisplayProcessor, Weact154Renderer};
#[cfg(feature = "eink_weact_154")]
use rmk::embassy_time::Duration;
use rmk::fido2::FidoService;
use rmk::host::HostService;
use rmk::keyboard::Keyboard;
use rmk::matrix::Matrix;
use rmk::processor::builtin::wpm::WpmProcessor;
use rmk::storage::{FlashMutex, SharedFlash, async_flash_wrapper};
use rmk::{KeymapData, initialize_keymap_and_storage, run_all};
use static_cell::StaticCell;

use crate::keymap::*;
use crate::vial::{VIAL_KEYBOARD_DEF, VIAL_KEYBOARD_ID};

::esp_bootloader_esp_idf::esp_app_desc!();

#[esp_rtos::main]
async fn main(_s: Spawner) {
    // Initialize the peripherals and bluetooth controller
    esp_println::logger::init_logger_from_env();
    let peripherals = esp_hal::init(esp_hal::Config::default().with_cpu_clock(CpuClock::max()));
    esp_alloc::heap_allocator!(size: 64 * 1024);
    let timg0 = TimerGroup::new(peripherals.TIMG0);
    esp_rtos::start(timg0.timer0, peripherals.FROM_CPU_INTR0);
    let _trng_source = TrngSource::new(peripherals.RNG, peripherals.ADC1);

    #[cfg(feature = "jtag_debug")]
    _s.spawn(jtag_console::run(peripherals.USB_DEVICE).unwrap());

    const BLE_CAPACITY: u8 = rmk::ble::calculate_esp_ble_capacity(0, rmk::ble::NUM_HOST_LINKS);
    let ble_config = esp_radio::ble::Config::default().with_max_connections(BLE_CAPACITY.into());
    let connector = BleConnector::new(peripherals.BT, ble_config).unwrap();
    let controller: ExternalController<_, 64> = ExternalController::new(connector);
    let central_addr = [0x18, 0xe2, 0x21, 0x80, 0xc0, 0xc7];

    // One flash driver is shared by RMK storage and the FIDO2 credential store.
    // The FIDO2 partition is the sector immediately before RMK's storage range.
    static FLASH: StaticCell<FlashMutex<FlashStorage>> = StaticCell::new();
    let flash = FLASH.init(Mutex::new(async_flash_wrapper(FlashStorage::new(peripherals.FLASH))));
    const FIDO_FLASH_RANGE: core::ops::Range<u32> = 0x3e_0000..0x3f_0000;
    let hmac = Hmac::new(peripherals.HMAC);

    // Initialize the IO pins
    let (row_pins, col_pins) = config_matrix_pins_esp!(peripherals: peripherals, input: [GPIO6, GPIO7, GPIO20, GPIO21], output: [GPIO3, GPIO4, GPIO5]);

    // RMK config
    let vial_config = VialConfig::new(VIAL_KEYBOARD_ID, VIAL_KEYBOARD_DEF, &[(0, 0), (1, 1)]);
    let storage_config = StorageConfig {
        start_addr: 0x3f0000,
        num_sectors: 16,
        ..Default::default()
    };
    let rmk_config = RmkConfig {
        vial_config,
        storage_config,
        ..Default::default()
    };

    // Initialze keyboard stuffs
    // Initialize the storage and keymap
    let mut keymap_data = KeymapData::new(keymap::get_default_keymap());
    let mut behavior_config = BehaviorConfig::default();
    let per_key_config = PositionalConfig::default();
    let (keymap, mut storage) = initialize_keymap_and_storage(
        &mut keymap_data,
        SharedFlash::new(flash),
        &storage_config,
        &mut behavior_config,
        &per_key_config,
    )
    .await;

    // Initialize the matrix and keyboard
    let debouncer = DefaultDebouncer::new();
    let mut matrix = Matrix::<_, _, _, ROW, COL, true>::new(row_pins, col_pins, debouncer);
    // let mut matrix = rmk::matrix::TestMatrix::<ROW, COL>::new();
    let mut keyboard = Keyboard::new(&keymap); // Initialize the light controller
    let host_service = HostService::new(&keymap, &rmk_config);

    let mut ble_transport = BleTransport::new(controller, central_addr, rmk_config).with_host_service(&host_service);
    let mut wpm_processor = WpmProcessor::new();
    let mut fido = FidoService::new(
        flash,
        FIDO_FLASH_RANGE,
        hmac,
        KeyId::Key0,
        cfg!(feature = "silent_auth"),
    );

    #[cfg(feature = "eink_weact_154")]
    {
        let spi = Spi::new(
            peripherals.SPI2,
            SpiConfig::default()
                .with_frequency(Rate::from_mhz(2))
                .with_mode(Mode::_0),
        )
        .unwrap()
        .into_async()
        .with_sck(peripherals.GPIO10)
        .with_mosi(peripherals.GPIO11);
        let cs = Output::new(peripherals.GPIO12, Level::High, OutputConfig::default());
        let dc = Output::new(peripherals.GPIO13, Level::Low, OutputConfig::default());
        let rst = Output::new(peripherals.GPIO14, Level::High, OutputConfig::default());
        let busy = Input::new(peripherals.GPIO15, InputConfig::default().with_pull(Pull::None));
        let eink = Weact154Eink::new(spi, cs, dc, rst, busy);
        let mut eink = DisplayProcessor::with_renderer(eink, Weact154Renderer::default())
            .with_min_render_interval(Duration::from_secs(1));
        run_all!(matrix, storage, ble_transport, wpm_processor, keyboard, fido, eink).await;
    }

    #[cfg(not(feature = "eink_weact_154"))]
    run_all!(matrix, storage, ble_transport, wpm_processor, keyboard, fido).await;
}

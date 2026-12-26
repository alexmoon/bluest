use std::sync::Arc;

use bluer::AdapterProperty;
use futures_core::Stream;
use futures_lite::StreamExt;

use crate::error::{ErrorKind, SysError as Error, SysResult as Result};
use crate::{AdapterEvent, AdvertisingDevice, ConnectionEvent, Device, DeviceId, Uuid};

#[derive(Default)]
pub struct AdapterConfig {
    /// Name of adapter to use.
    pub name: Option<String>,
}

/// The system's Bluetooth adapter interface.
///
/// The default adapter for the system may be accessed with the [`Adapter::default()`] method.
#[derive(Debug, Clone)]
pub struct AdapterImpl {
    inner: bluer::Adapter,
    session: Arc<bluer::Session>,
}

impl PartialEq for AdapterImpl {
    fn eq(&self, other: &Self) -> bool {
        self.inner.name() == other.inner.name()
    }
}

impl Eq for AdapterImpl {}

impl std::hash::Hash for AdapterImpl {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        self.inner.name().hash(state);
    }
}

impl AdapterImpl {
    /// Creates an interface to a Bluetooth adapter using the provided config.
    pub async fn with_config(config: AdapterConfig) -> Result<Self> {
        let session = Arc::new(bluer::Session::new().await?);
        let adapter = if let Some(name) = config.name {
            session.adapter(&name)
        } else {
            session.default_adapter().await
        };
        let adapter = adapter.map(|inner| AdapterImpl { inner, session })?;
        Ok(adapter)
    }

    /// A stream of [`AdapterEvent`] which allows the application to identify when the adapter is enabled or disabled.
    pub async fn events(&self) -> Result<impl Stream<Item = crate::Result<AdapterEvent>> + Send + Unpin + '_> {
        let stream = self.inner.events().await?;
        Ok(stream.filter_map(|event| match event {
            bluer::AdapterEvent::PropertyChanged(AdapterProperty::Powered(true)) => Some(Ok(AdapterEvent::Available)),
            bluer::AdapterEvent::PropertyChanged(AdapterProperty::Powered(false)) => {
                Some(Ok(AdapterEvent::Unavailable))
            }
            _ => None,
        }))
    }

    /// Asynchronously blocks until the adapter is available
    pub async fn wait_available(&self) -> Result<()> {
        let events = self.events();
        if !self.inner.is_powered().await? {
            events
                .await?
                .skip_while(|x| x.is_ok() && !matches!(x, Ok(AdapterEvent::Available)))
                .next()
                .await
                .ok_or_else(|| Error::new(ErrorKind::Internal, None, "adapter event stream closed unexpectedly"))??;
        }
        Ok(())
    }

    /// Check if the adapter is available
    pub async fn is_available(&self) -> Result<bool> {
        Ok(self.inner.is_powered().await?)
    }

    /// Attempts to create the device identified by `id`
    pub async fn open_device(&self, id: &DeviceId) -> Result<Device> {
        Device::new(self.session.clone(), &self.inner, id.0)
    }

    /// Finds all connected Bluetooth LE devices
    pub async fn connected_devices(&self) -> Result<Vec<Device>> {
        let mut devices = Vec::new();
        for device in self
            .inner
            .device_addresses()
            .await?
            .into_iter()
            .filter_map(|addr| Device::new(self.session.clone(), &self.inner, addr).ok())
        {
            if device.is_connected().await {
                devices.push(device);
            }
        }

        Ok(devices)
    }

    /// Finds all connected devices providing any service in `services`
    ///
    /// # Panics
    ///
    /// Panics if `services` is empty.
    pub async fn connected_devices_with_services(&self, services: &[Uuid]) -> Result<Vec<Device>> {
        assert!(!services.is_empty());

        let devices = self.connected_devices().await?;
        let mut res = Vec::new();
        for device in devices {
            // Don't enumerate GATT services here: that blocks on devices that never resolve them.
            let uuids = device.0.inner.uuids().await?.unwrap_or_default();
            if services.iter().any(|service| uuids.contains(service)) {
                res.push(device);
            }
        }

        Ok(res)
    }

    /// Starts scanning for Bluetooth advertising packets.
    ///
    /// Returns a stream of [`AdvertisingDevice`] structs which contain the data from the advertising packet and the
    /// [`Device`] which sent it. Scanning is automatically stopped when the stream is dropped. Inclusion of duplicate
    /// packets is a platform-specific implementation detail.
    ///
    /// If `services` is not empty, returns advertisements including at least one GATT service with a UUID in
    /// `services`. Otherwise returns all advertisements.
    pub async fn scan<'a>(
        &'a self,
        services: &'a [Uuid],
    ) -> Result<impl Stream<Item = AdvertisingDevice> + Send + Unpin + 'a> {
        // Scan LE only. The default "auto" transport interleaves BR/EDR inquiry, which halves the LE scan time.
        // If a discovery session is already active, the filter cannot change; keep the active one.
        let filter = bluer::DiscoveryFilter {
            transport: bluer::DiscoveryTransport::Le,
            ..Default::default()
        };
        if let Err(err) = self.inner.set_discovery_filter(filter).await
            && err.kind != bluer::ErrorKind::DiscoveryActive
        {
            return Err(err.into());
        }

        // BlueZ emits DeviceAdded once per device. Devices already known to BlueZ get their RSSI and fresh
        // advertisement data only in later property changes, so also emit on changes.
        Ok(self
            .inner
            .discover_devices_with_changes()
            .await?
            .then(move |event| {
                Box::pin(async move {
                    match event {
                        bluer::AdapterEvent::DeviceAdded(addr) => {
                            let device = Device::new(self.session.clone(), &self.inner, addr).ok()?;
                            if !device.is_connected().await {
                                let adv_data = device.0.adv_data().await;
                                let rssi = device.rssi().await.ok();
                                Some(AdvertisingDevice { device, adv_data, rssi })
                            } else {
                                None
                            }
                        }
                        _ => None,
                    }
                })
            })
            .filter_map(|x| x)
            .filter(|x: &AdvertisingDevice| {
                services.is_empty() || x.adv_data.services.iter().any(|y| services.contains(y))
            }))
    }

    /// Finds Bluetooth devices providing any service in `services`.
    ///
    /// Returns a stream of [`Device`] structs with matching connected devices returned first. If the stream is not
    /// dropped before all matching connected devices are consumed then scanning will begin for devices advertising any
    /// of the `services`. Scanning will continue until the stream is dropped. Inclusion of duplicate devices is a
    /// platform-specific implementation detail.
    pub async fn discover_devices<'a>(
        &'a self,
        services: &'a [Uuid],
    ) -> Result<impl Stream<Item = crate::Result<Device>> + Send + Unpin + 'a> {
        Ok(self
            .inner
            .discover_devices()
            .await?
            .then(move |event| {
                Box::pin(async move {
                    match event {
                        bluer::AdapterEvent::DeviceAdded(addr) => {
                            let device = match Device::new(self.session.clone(), &self.inner, addr) {
                                Ok(device) => device,
                                Err(err) => return Some(Err(err.into_inner())),
                            };

                            if services.is_empty() {
                                Some(Ok(device))
                            } else {
                                match device.0.inner.uuids().await {
                                    Ok(uuids) => {
                                        let uuids = uuids.unwrap_or_default();
                                        if services.iter().any(|x| uuids.contains(x)) {
                                            Some(Ok(device))
                                        } else {
                                            None
                                        }
                                    }
                                    Err(err) => Some(Err(Error::from(err).into_inner())),
                                }
                            }
                        }
                        _ => None,
                    }
                })
            })
            .filter_map(|x| x))
    }

    /// Connects to the [`Device`]
    pub async fn connect_device(&self, device: &Device) -> Result<()> {
        device.0.inner.connect().await.map_err(Into::into)
    }

    /// Disconnects from the [`Device`]
    pub async fn disconnect_device(&self, device: &Device) -> Result<()> {
        device.0.inner.disconnect().await.map_err(Into::into)
    }

    /// Monitors a device for connection/disconnection events.
    #[inline]
    pub async fn device_connection_events<'a>(
        &'a self,
        device: &'a Device,
    ) -> Result<impl Stream<Item = ConnectionEvent> + Send + Unpin + 'a> {
        let events = device.0.inner.events().await?;
        Ok(events.filter_map(|ev| match ev {
            bluer::DeviceEvent::PropertyChanged(bluer::DeviceProperty::Connected(false)) => {
                Some(ConnectionEvent::Disconnected)
            }
            bluer::DeviceEvent::PropertyChanged(bluer::DeviceProperty::Connected(true)) => {
                Some(ConnectionEvent::Connected)
            }
            _ => None,
        }))
    }
}

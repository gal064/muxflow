import AVFoundation
import ExpoModulesCore
import Foundation
import UIKit

public final class MuxflowSshModule: Module {
  private let registry = DispatchQueue(label: "dev.muxflow.ssh.registry")
  private var transports: [Target: MFSSHTransport] = [:]
  private var channels: [String: MFSSHTransport] = [:]
  /// Main queue only. Lets iOS's expiration and a late JS end both finish a task safely.
  private var backgroundTasks = Set<UIBackgroundTaskIdentifier>()

  private struct Target: Hashable {
    let host: String
    let port: Int
    let user: String
  }

  public func definition() -> ModuleDefinition {
    Name("MuxflowSsh")
    Events("onSshEvent")

    // Every SSH function runs on `registry`, never on Expo's default queue. That
    // queue is one serial queue for every Expo module in the app, and modules
    // block it: expo-notifications' getPermissionsAsync waits on a semaphore for
    // iOS's notification settings, which hold while the permission prompt is up.
    // On the default queue a write queued behind it waited too, so a phone that
    // had just connected sent nothing until the prompt was answered.
    AsyncFunction("generateKeyPair") { (promise: Promise) in
      do { promise.resolve(["publicKeyOpenSsh": try SshKeyStore.generate()]) }
      catch { promise.reject("E_KEYCHAIN", "Could not store the SSH key") }
    }.runOnQueue(registry)
    AsyncFunction("getPublicKey") { (promise: Promise) in
      do { promise.resolve(try SshKeyStore.load().map(SshKeyStore.publicLine)) }
      catch { promise.reject("E_KEYCHAIN", "Could not read the SSH key") }
    }.runOnQueue(registry)
    AsyncFunction("deleteKeyPair") { (promise: Promise) in
      do { try SshKeyStore.delete(); promise.resolve() }
      catch { promise.reject("E_KEYCHAIN", "Could not delete the SSH key") }
    }.runOnQueue(registry)
    AsyncFunction("connect") { (identifier: String, raw: [String: Any], command: String, fingerprint: String?, promise: Promise) in
      guard self.channels[identifier] == nil,
            let host = raw["host"] as? String, !host.isEmpty,
            // Expo hydrates numbers in [String: Any] as Double.
            let rawPort = raw["port"] as? Double,
            let port = Int(exactly: rawPort), (1...65535).contains(port),
            let user = raw["user"] as? String, !user.isEmpty else {
        promise.reject("E_TARGET", "Invalid SSH target or duplicate channel")
        return
      }
      let target = Target(host: host.lowercased(), port: port, user: user)
      do {
        var transport = self.transports[target]
        if transport?.acceptingChannels != true {
          let pem = try SshKeyStore.load().map(SshKeyStore.pem)
          transport = MFSSHTransport(host: host, port: port, user: user, privatePem: pem) { [weak self] event in
            self?.receive(event)
          }
          self.transports[target] = transport
        }
        guard let transport else {
          promise.reject("E_SOCKET", "Could not create SSH transport")
          return
        }
        self.channels[identifier] = transport
        transport.open(identifier, command: command, fingerprint: fingerprint)
        promise.resolve()
      } catch {
        promise.reject("E_KEYCHAIN", "Could not read the SSH key")
      }
    }.runOnQueue(registry)
    AsyncFunction("trustHostKey") { (identifier: String, fingerprint: String, promise: Promise) in
      self.channels[identifier]?.trust(identifier, fingerprint: fingerprint)
      promise.resolve()
    }.runOnQueue(registry)
    AsyncFunction("write") { (identifier: String, base64: String, promise: Promise) in
      guard let data = Data(base64Encoded: base64), let transport = self.channels[identifier] else {
        promise.reject("E_WRITE", "Invalid payload or closed SSH channel")
        return
      }
      transport.write(identifier, data: data) { error in
        if let error { promise.reject("E_WRITE", error) }
        else { promise.resolve() }
      }
    }.runOnQueue(registry)
    AsyncFunction("close") { (identifier: String, promise: Promise) in
      self.channels[identifier]?.close(identifier)
      promise.resolve()
    }.runOnQueue(registry)
    // A finite grace for one pending user-initiated send, never a way to keep
    // SSH alive. iOS decides how long it lasts; when it ends, the app suspends.
    AsyncFunction("beginBackgroundTask") { () -> Int in
      var task = UIBackgroundTaskIdentifier.invalid
      task = UIApplication.shared.beginBackgroundTask(withName: "muxflow-voice-send") { [weak self] in
        self?.finishBackgroundTask(task)
      }
      if task != .invalid { self.backgroundTasks.insert(task) }
      return task.rawValue
    }.runOnQueue(.main)
    AsyncFunction("endBackgroundTask") { (rawValue: Int) in
      self.finishBackgroundTask(UIBackgroundTaskIdentifier(rawValue: rawValue))
    }.runOnQueue(.main)
    // Voice mode pauses other apps' audio by holding the app's one audio
    // session active (expo-audio configures it not to mix) until voice mode is
    // left; deactivating with `notifyOthersOnDeactivation` lets them resume.
    // Not expo-audio's `setIsAudioActiveAsync`: turning that off also refuses
    // every later `play()` until it is turned on again.
    AsyncFunction("holdVoiceAudioFocus") { () -> Bool in
      do {
        try AVAudioSession.sharedInstance().setActive(true)
        return true
      } catch {
        return false
      }
    }
    AsyncFunction("releaseVoiceAudioFocus") {
      try AVAudioSession.sharedInstance().setActive(false, options: .notifyOthersOnDeactivation)
    }
    OnDestroy {
      // A reload in voice mode must not leave other apps paused: the new JS starts with no hold.
      _ = try? AVAudioSession.sharedInstance().setActive(false, options: .notifyOthersOnDeactivation)
      self.registry.async {
        for (identifier, transport) in self.channels { transport.close(identifier) }
      }
    }
  }

  private func finishBackgroundTask(_ task: UIBackgroundTaskIdentifier) {
    guard backgroundTasks.remove(task) != nil else { return }
    UIApplication.shared.endBackgroundTask(task)
  }

  private func receive(_ event: [String: Any]) {
    registry.async {
      if event["type"] as? String == "closed", let identifier = event["connectionId"] as? String {
        self.channels.removeValue(forKey: identifier)
        self.transports = self.transports.filter { $0.value.acceptingChannels }
      }
      self.sendEvent("onSshEvent", event)
    }
  }
}

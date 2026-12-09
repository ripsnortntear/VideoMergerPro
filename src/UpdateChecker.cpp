#include "UpdateChecker.h"
#include <QJsonDocument>
#include <QJsonObject>
#include <QJsonArray>
#include <QStandardPaths>
#include <QDir>
#include <QFileInfo>
#include <QProcess>
#include <QCoreApplication>

UpdateChecker::UpdateChecker(QString currentVersion, QObject *parent)
    : QObject(parent)
    , m_currentVersion(std::move(currentVersion)) {}

UpdateChecker::~UpdateChecker() {
    if (m_reply) {
        m_reply->disconnect(this);
        if (m_reply->isRunning()) {
            m_reply->abort();
        }
        m_reply->deleteLater();
        m_reply = nullptr;
    }
    if (m_installerFile.isOpen()) {
        m_installerFile.close();
    }
}

void UpdateChecker::checkForUpdates(bool manual) {
    if (m_reply) {
        m_reply->disconnect(this);
        if (m_reply->isRunning()) {
            m_reply->abort();
        }
        m_reply->deleteLater();
        m_reply = nullptr;
    }

    m_manualCheck = manual;
    QUrl url(QString("https://api.github.com/repos/%1/releases/latest").arg(m_repoPath));
    QNetworkRequest request(url);
    request.setHeader(QNetworkRequest::UserAgentHeader, "VideoMergerPro-App");
    request.setAttribute(QNetworkRequest::RedirectPolicyAttribute, QNetworkRequest::NoLessSafeRedirectPolicy);

    m_reply = m_netManager.get(request);
    connect(m_reply, &QNetworkReply::finished, this, &UpdateChecker::onCheckFinished);
}

bool UpdateChecker::isNewerVersion(const QString &latestTag, const QString &currentTag) {
    auto clean = [](QString s) {
        if (s.startsWith('v', Qt::CaseInsensitive)) s.remove(0, 1);
        return s;
    };

    QStringList lParts = clean(latestTag).split('.');
    QStringList cParts = clean(currentTag).split('.');

    while (lParts.size() < 3) lParts << "0";
    while (cParts.size() < 3) cParts << "0";

    for (int i = 0; i < 3; ++i) {
        int lNum = lParts[i].toInt();
        int cNum = cParts[i].toInt();
        if (lNum > cNum) return true;
        if (lNum < cNum) return false;
    }
    return false;
}

void UpdateChecker::onCheckFinished() {
    if (!m_reply) return;

    // Detach m_reply before emitting signals so synchronous slots that start a
    // download do not have their new m_reply deleted when this function returns.
    QNetworkReply *reply = m_reply;
    m_reply = nullptr;
    reply->deleteLater();

    if (reply->error() == QNetworkReply::NoError) {
        QByteArray data = reply->readAll();
        QJsonDocument doc = QJsonDocument::fromJson(data);
        if (doc.isObject()) {
            QJsonObject obj = doc.object();
            QString tagName = obj["tag_name"].toString();
            QString body = obj["body"].toString();
            QJsonArray assets = obj["assets"].toArray();

            QString setupUrl;
            for (const auto &v : assets) {
                QJsonObject asset = v.toObject();
                QString name = asset["name"].toString();
                if (name.endsWith(".exe", Qt::CaseInsensitive)) {
                    setupUrl = asset["browser_download_url"].toString();
                    break;
                }
            }

            if (!setupUrl.isEmpty() && isNewerVersion(tagName, m_currentVersion)) {
                emit updateAvailable(tagName, body, setupUrl);
            } else if (m_manualCheck) {
                emit upToDate(m_currentVersion);
            }
        } else if (m_manualCheck) {
            emit checkFailed("Malformed response from GitHub API.");
        }
    } else if (m_manualCheck) {
        emit checkFailed(reply->errorString());
    }
}

void UpdateChecker::downloadAndInstallUpdate(const QString &downloadUrl, const QString &fileName) {
    QUrl url(downloadUrl);
    if (!url.isValid() || url.scheme().compare("https", Qt::CaseInsensitive) != 0) {
        emit downloadFinished(false, "Refusing to download update from non-HTTPS URL.");
        return;
    }

    // Sanitize filename to prevent path traversal from untrusted release tags.
    QString safeName = QFileInfo(fileName).fileName();
    safeName.replace('/', '_').replace('\\', '_');
    if (safeName.isEmpty()) {
        safeName = "VideoMergerPro_Setup.exe";
    }

    if (m_installerFile.isOpen()) {
        m_installerFile.close();
    }

    QString tempDir = QStandardPaths::writableLocation(QStandardPaths::TempLocation);
    m_installerFile.setFileName(tempDir + "/" + safeName);

    if (!m_installerFile.open(QIODevice::WriteOnly)) {
        emit downloadFinished(false, "Could not open temporary installer path: " + m_installerFile.errorString());
        return;
    }

    QNetworkRequest request(url);
    request.setHeader(QNetworkRequest::UserAgentHeader, "VideoMergerPro-Updater");
    // Ensure Qt follows redirects across domains (GitHub -> AWS S3) over HTTPS only
    request.setAttribute(QNetworkRequest::RedirectPolicyAttribute, QNetworkRequest::NoLessSafeRedirectPolicy);

    if (m_reply) {
        m_reply->disconnect(this);
        if (m_reply->isRunning()) {
            m_reply->abort();
        }
        m_reply->deleteLater();
        m_reply = nullptr;
    }

    m_reply = m_netManager.get(request);

    connect(m_reply, &QNetworkReply::downloadProgress, this, &UpdateChecker::onDownloadProgress);
    connect(m_reply, &QNetworkReply::readyRead, this, [this]() {
        if (m_reply && m_installerFile.isOpen()) {
            QByteArray chunk = m_reply->readAll();
            if (m_installerFile.write(chunk) != chunk.size()) {
                m_reply->abort();
            }
        }
    });
    connect(m_reply, &QNetworkReply::finished, this, &UpdateChecker::onDownloadFinished);
}

void UpdateChecker::cancelDownload() {
    if (m_reply && m_reply->isRunning()) {
        m_reply->abort();
    }
}

void UpdateChecker::onDownloadProgress(qint64 received, qint64 total) {
    emit downloadProgress(received, total);
}

void UpdateChecker::onDownloadFinished() {
    if (!m_reply) return;

    m_installerFile.close();

    if (m_reply->error() != QNetworkReply::NoError) {
        QString err = m_reply->errorString();
        m_reply->deleteLater();
        m_reply = nullptr;
        m_installerFile.remove();
        emit downloadFinished(false, "Download failed: " + err);
        return;
    }

    m_reply->deleteLater();
    m_reply = nullptr;

    emit downloadFinished(true, QString());

    QString installerPath = QDir::toNativeSeparators(m_installerFile.fileName());
    QProcess::startDetached(installerPath, {});

    QCoreApplication::quit();
}
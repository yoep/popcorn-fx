package com.github.yoep.popcorn.ui.view.controllers.common.sections;

import com.github.yoep.popcorn.backend.events.ErrorNotificationEvent;
import com.github.yoep.popcorn.backend.events.EventPublisher;
import com.github.yoep.popcorn.backend.events.ShowAboutEvent;
import com.github.yoep.popcorn.backend.info.ComponentInfo;
import com.github.yoep.popcorn.backend.lib.FxChannel;
import com.github.yoep.popcorn.backend.lib.ipc.protobuf.GetApplicationVersionRequest;
import com.github.yoep.popcorn.backend.lib.ipc.protobuf.GetApplicationVersionResponse;
import com.github.yoep.popcorn.backend.lib.ipc.protobuf.Update;
import com.github.yoep.popcorn.backend.lib.ipc.protobuf.UpdateEvent;
import com.github.yoep.popcorn.backend.messages.UpdateMessage;
import com.github.yoep.popcorn.backend.updater.UpdateEventListener;
import com.github.yoep.popcorn.backend.updater.UpdateService;
import com.github.yoep.popcorn.backend.utils.LocaleText;
import com.github.yoep.popcorn.ui.events.CloseAboutEvent;
import com.github.yoep.popcorn.ui.events.ShowUpdateEvent;
import com.github.yoep.popcorn.ui.events.SuccessNotificationEvent;
import com.github.yoep.popcorn.ui.font.controls.Icon;
import com.github.yoep.popcorn.ui.view.controls.AboutDetails;
import com.github.yoep.popcorn.ui.view.controls.ImageCover;
import com.github.yoep.popcorn.ui.view.services.AboutSectionService;
import com.github.yoep.popcorn.ui.view.services.ImageService;
import javafx.animation.Animation;
import javafx.animation.RotateTransition;
import javafx.application.Platform;
import javafx.fxml.FXML;
import javafx.fxml.Initializable;
import javafx.scene.control.Button;
import javafx.scene.control.Label;
import javafx.scene.image.ImageView;
import javafx.scene.input.KeyCode;
import javafx.scene.input.KeyEvent;
import javafx.scene.input.MouseEvent;
import javafx.util.Duration;
import lombok.RequiredArgsConstructor;
import lombok.extern.slf4j.Slf4j;

import java.net.URL;
import java.util.List;
import java.util.ResourceBundle;

@Slf4j
@RequiredArgsConstructor
public class AboutSectionController implements Initializable {
    private final AboutSectionService aboutService;
    private final ImageService imageService;
    private final EventPublisher eventPublisher;
    private final UpdateService updateService;
    private final LocaleText localeText;
    private final FxChannel fxChannel;

    private final RotateTransition updateAnimation = new RotateTransition(Duration.seconds(1));

    @FXML
    ImageCover backgroundCover;
    @FXML
    ImageView logoImage;
    @FXML
    Label versionLabel;
    @FXML
    Label newVersionLabel;
    @FXML
    AboutDetails playersPane;
    @FXML
    Button updateButton;
    @FXML
    Icon updateIcon;

    @Override
    public void initialize(URL url, ResourceBundle resourceBundle) {
        initializeLogo();
        initializeBackgroundCover();
        initializeLabels();
        initializeListeners();
        initializeButton();
    }

    private void initializeLogo() {
        imageService.loadResource("icon.png")
                .thenAccept(e -> logoImage.setImage(e));
    }

    private void initializeBackgroundCover() {
        imageService.loadResource("bg-header.jpg")
                .thenAccept(e -> backgroundCover.setImage(e));
    }

    private void initializeLabels() {
        fxChannel.send(GetApplicationVersionRequest.getDefaultInstance(), GetApplicationVersionResponse.parser())
                .thenAccept(response -> Platform.runLater(() -> {
                    versionLabel.setText(response.getVersion());
                }));
    }

    private void initializeListeners() {
        aboutService.addListener(AboutSectionController.this::onPlayersChanged);
        eventPublisher.register(ShowAboutEvent.class, event -> {
            Platform.runLater(() -> updateButton.requestFocus());
            return event;
        });
        aboutService.updateAll();
    }

    private void initializeButton() {
        updateAnimation.setNode(updateButton.getGraphic());
        updateAnimation.setCycleCount(Animation.INDEFINITE);
        updateAnimation.setFromAngle(0.0);
        updateAnimation.setToAngle(360.0);
        updateService.addListener(new UpdateEventListener() {
            @Override
            public void onStateChanged(UpdateEvent.StateChanged event) {
                onUpdateStateChanged(event.getNewState());
            }

            @Override
            public void onDownloadProgress(UpdateEvent.DownloadProgress event) {
                // no-op
            }
        });
        updateService.getState().whenComplete((state, throwable) -> {
            if (throwable == null) {
                onUpdateStateChanged(state);
            } else {
                log.error("Failed to retrieve update state", throwable);
            }
        });
    }

    private void onUpdateStateChanged(Update.State newState) {
        Platform.runLater(() -> {
            switch (newState) {
                case CHECKING_FOR_NEW_VERSION -> {
                    updateButton.setText(localeText.get(UpdateMessage.CHECKING_FOR_UPDATES));
                    updateIcon.setText(Icon.REFRESH_UNICODE);
                    newVersionLabel.setText(null);
                    updateAnimation.playFromStart();
                }
                case UPDATE_AVAILABLE -> {
                    updateButton.setText(localeText.get(UpdateMessage.DOWNLOAD_UPDATE));
                    updateIcon.setText(Icon.DOWNLOAD_UNICODE);
                    updateService.getUpdateInfo().whenComplete((info, throwable) -> {
                        if (throwable == null) {
                            info.ifPresent(e -> Platform.runLater(() -> newVersionLabel.setText(localeText.get(UpdateMessage.NEW_VERSION, e.getApplication().getVersion()))));
                        } else {
                            log.error("Failed to retrieve version info", throwable);
                        }
                    });
                    updateAnimation.stop();
                }
                case NO_UPDATE_AVAILABLE -> {
                    updateButton.setText(localeText.get(UpdateMessage.CHECK_FOR_NEW_UPDATES));
                    updateIcon.setText(Icon.REFRESH_UNICODE);
                    newVersionLabel.setText(null);
                    updateAnimation.stop();
                }
                case ERROR -> {
                    updateButton.setText(localeText.get(UpdateMessage.NO_UPDATE_AVAILABLE));
                    updateIcon.setText(Icon.TIMES_UNICODE);
                    newVersionLabel.setText(null);
                    updateAnimation.stop();
                }
            }
        });
    }

    private void onPlayersChanged(List<ComponentInfo> players) {
        Platform.runLater(() -> playersPane.setItems(players));
    }

    private void onUpdateAction() {
        updateService.getState().whenComplete((state, throwable) -> {
            if (throwable == null) {
                onUpdateState(state);
            } else {
                log.error("Failed to get update state", throwable);
                eventPublisher.publish(new ErrorNotificationEvent(this, localeText.get(UpdateMessage.ERROR)));
            }
        });
    }

    private void onUpdateState(Update.State state) {
        if (state == Update.State.UPDATE_AVAILABLE) {
            eventPublisher.publish(new ShowUpdateEvent(this));
        } else {
            updateService.checkForUpdates().whenComplete((isUpdateAvailable, throwable) -> {
                if (throwable == null) {
                    // the update available notification is already published by the UpdateService
                    // so don't publish/show it twice
                    if (!isUpdateAvailable) {
                        eventPublisher.publish(new SuccessNotificationEvent(this, localeText.get(UpdateMessage.LATEST_VERSION)));
                    }
                } else {
                    log.error("Failed to check for updates", throwable);
                    eventPublisher.publish(new ErrorNotificationEvent(this, localeText.get(UpdateMessage.ERROR)));
                }
            });
        }
    }

    @FXML
    void onAboutPressed(KeyEvent event) {
        if (event.getCode() == KeyCode.BACK_SPACE || event.getCode() == KeyCode.ESCAPE) {
            event.consume();
            eventPublisher.publish(new CloseAboutEvent(this));
        }
    }

    @FXML
    void onUpdateClicked(MouseEvent event) {
        event.consume();
        onUpdateAction();
    }

    @FXML
    void onUpdatePressed(KeyEvent event) {
        if (event.getCode() == KeyCode.ENTER) {
            event.consume();
            onUpdateAction();
        }
    }
}
